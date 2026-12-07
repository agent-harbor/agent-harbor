---
title: Hub-Synced Session Search
status: Draft
last_updated: 2026-12-03
---

# Hub-Synced Session Search

Authoritative requirements (operator, 2026-11-17 to 2026-11-30) for searching
every agent session and chat on the hub from any device. The design of the
archive and its index is [Fleet-Session-Archive.md](Fleet-Session-Archive.md);
the plan is [the milestones file](../milestones/2026-11-23-Hub-Synced-Session-Search.milestones.org).

## HSS-AREQ1: Scope is the OSS hub first

Operator, 2026-11-17: all sessions from all fleet hosts are indexed and
searchable on the hub (tenant zero, macbook-2012). Commercial tenants come
later; their per-tenant database and AgentHarborOS holder stay under FSA12 and
[Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md).

- _Observed by:_ the acceptance runbook of HSS7 on the OSS hub.

## HSS-AREQ2: New sessions are indexed automatically, by default

Operator: "I'd like all new sessions to be automatically index (this could be a
fleet setting, although it should also be the default in agent harbor)."

- A finished session is findable without an import step; live sessions are
  indexed as they grow. The fleet setting for the native import is separate and
  does not gate this.
- _Observed by:_ the HSS5 test that a new session is found by a phrase of its
  prompt within a minute.

## HSS-AREQ3: Chats from other services sync on demand

Operator: "I consider these on-demand sync operations. If possible, we can
recover the HMS store, if not, we'll have to do the re-import again."

- An on-demand operation brings ChatGPT-style chats into the hub index and is
  safe to re-run. The old HMS store is recovered if possible; otherwise the
  chats are re-imported.
- The old HMS store is both counted and re-imported:
  - **Counted.** The copy of the production hub's state on high-mem-server
    (`~/ah-hub-staging-25.3`) is read only, and only through a copy of it. Its
    chat rows are counted and compared with the live hub and with the export
    bundles. What neither the hub nor the bundles hold is reported.
  - **Re-imported.** The export bundles are imported into the hub: the newest
    (hbr6), plus hbr5 for any chat hbr6 lacks. The import is safe to re-run,
    so chats the hub already holds are left unchanged.
  - **Only into the hub on macbook-2012**, whose key store already works. No
    headless host gets `key-storage = "file"` or a keyring change for this.
  - **After the hub can take it.** The real import into the hub waits until
    the hub's memory fix (hff17) is verified, and is coordinated with the
    owner of hub deploys. Preparing it and a dry run do not wait.
  - _Approved 2026-12-07 by ZK (how to recover the old HMS chat store)._
- _Observed by:_ the HSS6 idempotence test; the HMS count report.

## HSS-AREQ4: Chats made by Agent Harbor's browser automation are indexed on creation

Operator: "When agent harbor itself uses browser automation to create
sessions, it indexes them in the hub."

- _Observed by:_ the HSS6 test that such a chat is searchable without any sync.

## HSS-AREQ5: The WebUI search box sits where the storybook puts it and speaks the `?` filter language

Operator: the search must be in the WebUI "with the same position of the search
box as the design of the dashboard and task details page from StoryBook", and
(2026-11-24) must use the practice of `?` as the trigger that completes terms
such as `agent:` and `host:`.

- The box is the sidebar filter box of
  [WHOME-AREQ9](WebUI-PRD.md#whome-areq9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help),
  on the dashboard and on task details, with its `?` menu, the `?key:` alias
  and the placeholder ending "Type ? for help".
- _Observed by:_ the HSS4 Playwright test.

## HSS-AREQ6: The CLI serves humans and agents with the same query language

Operator: "There should be a CLI interfaces designed for both humans and agents
to find sessions matching various queries (sophisticated operators should be
available)."

- `ah search --sessions` speaks the WebUI's filter language, extended with the
  keys of HSS2, and has stable machine-readable output.
- _Observed by:_ the HSS2 operator matrix and the HSS3 end-to-end test.

## HSS-AREQ7: The search box searches everything, narrowed by a scope

Operator direction, 2026-11-30 (relayed by agent-upgrades): "the search box in
the WebUI's upper right searches EVERYTHING: session titles and handles,
session contents, issues, milestones, and so on."

- With no scope the box searches every kind of item at once.
- A scope filter narrows it. The scopes are `title:` (session titles),
  `session:` (session handles and ids), `content:` (session contents),
  `issue:` and `milestone:`. More scopes can be added through the key
  catalogue of HSS2 without changing the box.
- Session scopes are served by the hub's session index; `issue:` and
  `milestone:` by the daemon's workspace index (HSS8).
- _Observed by:_ the HSS2 operator matrix and the HSS8 end-to-end test.

## HSS-AREQ8: Typing `?` proposes the search scope and the other operators

Operator direction, 2026-11-30: keep the UX pattern the operator already uses in
the inbox and the sidebar filter box
([WHOME-AREQ9](WebUI-PRD.md#whome-areq9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help)):
typing `?` opens a completion that proposes a **search scope** filter and the
other operators that affect the search (the shared filter language).

- The scope keys come first in the menu; choosing one inserts `key:` without
  the question mark; `?key:` stays an alias of `key:`.
- _Observed by:_ the HSS4 Playwright test.

## HSS-AREQ9: Global shortcuts focus the search box with a scope entered

Operator direction, 2026-11-30: global shortcuts focus the search box with a
scope operator already entered, so there is a quick shortcut for, for example,
searching only session titles.

- Direct key combinations, no chords (operator, 2026-11-30, relayed by
  agent-upgrades):

  | Action                                      | Key                      |
  | ------------------------------------------- | ------------------------ |
  | Focus the box, no scope (search everything) | Ctrl+K / ⌘K              |
  | Focus the box with `title:` entered         | Ctrl+Shift+K / ⌘+Shift+K |

- The other scopes (`session:`, `content:`, `issue:`, `milestone:`) have no
  dedicated keys; they are reached through the `?` completion
  ([HSS-AREQ8](#hss-areq8-typing--proposes-the-search-scope-and-the-other-operators)).
- The keys do not clash with an existing global shortcut. Left alone: Ctrl+N /
  ⌘N (new draft), Ctrl+M / ⌘M (manager message on task details), Ctrl+F and `/`
  (timeline search on task details), Ctrl+G, Ctrl+Shift+O. `/` is not used for
  global focus, because the timeline's search owns it on task details.
- The shortcuts are listed in the Keyboard Shortcuts table of the settings
  page.
- _Observed by:_ the HSS4 Playwright test: each combination focuses the box
  with the stated scope; neither fires while typing in another field.

## The search box (HSS4)

☐ Proposed by the HSS4 implementation (2026-12-03), for the operator's
review: what HSS-AREQ5 to HSS-AREQ9 leave to the implementation. Implemented
in `webui/shared/src/components/task-details/SessionSearchBox.tsx` and
`webui/shared/src/lib/session-search-results.ts`.

### Where the box is

- The box is the top bar's search box, in the upper right (HSS-AREQ7), on
  every page that has one: the dashboard (the shell's bar, as on every page in
  the app shell), task details, where the storybook draws it
  (`shell-top-bar--search-completions`), the home and Manager conversation
  pages and the workspace index. It is one component, so the HSS-AREQ9
  shortcuts work on each of these pages. It is the filter box of
  [WHOME-AREQ9](WebUI-PRD.md#whome-areq9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help)
  in the sense of HSS-AREQ5: the same box component as the sidebars' filter
  boxes, at the bar's 28 px height, with the `?` menu, the `?key:` alias, the
  placeholder ending "Type ? for help" and the one background token
  (`--surface-input`).
- The equal-top-edges check of RS-AREQ19 is between the two sidebars' filter
  boxes. It applies where both exist (task details). The dashboard has no
  right sidebar panel, so it has one sidebar filter box.
- The box replaced the earlier top bar search (`TopBarSearch`) on each of
  these pages. What that search found and the box's sources do not cover is
  kept as a page's own kind (below): the tree's Manager conversations, and the
  workspace's documents on task details.

### Kinds of item

_Decision:_ each kind of item is served by a source that names the catalogue
`items` value it serves (`sessions` today; `issues` and `milestones` with
HSS8). Which sources a query reaches follows from the catalogue alone:

- with a scope key, only the kinds its scope keys name (several scope keys
  are alternatives);
- a filter whose key applies to one kind (`agent:`, sessions) keeps only that
  kind; a key of `all` items keeps every kind of the catalogue;
- a page's own kind that the catalogue does not name answers free text alone,
  with no scope and no filter. These are the Manager conversations of the left
  sidebar's tree (on the shell's bar, the home and conversation pages and the
  workspace index) and, on task details, the workspace's documents (its
  semantic index), which the bar's search served before HSS4. The tree's
  sessions, which the earlier search on those pages also listed, come from the
  hub's session search instead.

Adding a kind adds a source and, for a new scope, a catalogue entry; the box
does not change.

### What the box sends

- `GET /api/v1/search/sessions?q=<query>&limit=20`. `q` is the query's valid
  terms in canonical form, in the order typed and one space apart: a sigil or
  `?key:` term written out as `key:value`, a pending `?` dropped, a term with
  an error left out (the "Errors" rule below). `?host:x` and `host:x` send the
  same request.
- Nothing is sent while the query has no valid term (a lone `?`), and a query
  whose canonical form equals the last one sent is not sent again. A newer
  query cancels the request of an older one.
- The hub's parse is authoritative. Until the backend work after SDS30 lands,
  the hub reads `q` as free text.
- _Design detail, 2026-12-05:_ until then an exclusion (`-draft`) is left
  out of `q`, as a term with an error is. Today's hub reads `q` as plain
  words, so `-draft` sent there would search for `draft`, the opposite of
  what was asked; left out, the search finds more than was asked, never the
  opposite. The term is not underlined, since it is valid. When the hub reads
  the language, the box sends it like any other term
  (`planSearch` in `webui/shared/src/lib/session-search-results.ts`).

### The hits

- The hits drop down under the box (no modal, the operator 2026-11-19), in a
  group per kind with the kind's name as its heading, in the sources' order.
  Each hit has its kind as a tag.
- A session hit shows its title (a link to `/tasks/<session id>`), its excerpt
  (the hub's `matched_snippet`), and badges for its source, host and agent,
  and a **Recording** link to `GET /api/v1/sessions/<id>/recording` for a
  session the hub holds. A native session found in place has no recording
  link.
- The source badge uses the `source:` key's values: `imported` for a hit that
  carries native provenance (a native session id or file) or is a native
  session found in place, else `native`. The host badge is the hit's host
  name, or else the executor it ran on (`local` for the hub itself). Once the
  hub reports the `chat` and `browser` sources, the badge shows them.
- A kind whose search fails shows its error line. The other kinds still show
  their hits. "No matches" is shown when no kind has a hit and not every kind
  failed. "Searching…" shows while the hub has not answered.
- While the completion menu is open it owns ↑, ↓, Enter, Tab and Esc. Else ↑
  and ↓ move through the hits, Enter opens the active one, Esc closes the
  hits, and a second Esc leaves the box.

### Keys and values

- Ctrl+K / ⌘K focuses the box and selects its text, so what is typed next
  replaces it and has no scope. Ctrl+Shift+K / ⌘+Shift+K replaces the text with
  `title:` and puts the caret after it. Nothing is searched until more is
  typed. Both keys also work with the focus in the box itself. "Another field"
  (HSS-AREQ9) is an `input`, `textarea`, `select`, an editable element, or the
  terminal. The keys are listed in the settings page's Keyboard Shortcuts
  table and in the status bar's All shortcuts list, from one registry
  (`webui/shared/src/lib/search-shortcuts.ts`).
- After `key:` the menu completes values from the hub's existing endpoints:
  `agent:` the agent types (`GET /api/v1/agents`), `host:` the registered
  executors (`GET /api/v1/executors`), `repo:` the indexed repositories
  (`GET /api/v1/repos`). `source:` and the other enumerations come from the
  catalogue. A failed read leaves its key without values.
- Not served yet: no endpoint lists the hosts, agents and repositories of the
  _indexed_ sessions (as `GET /api/v1/chat-history/facets` does for the
  history). A host that only imported sessions and is not a registered
  executor is not offered. Such an endpoint is backend work after SDS30.
- The placeholder names the kinds the box searches and ends with "Type ? for
  help" ("Search sessions, docs… Type ? for help" on task details).

## The session-search query language (HSS2)

✓ Approved 2026-12-03 by Zahary Karadjov, the operator (relayed by
session-search-mgr): the
rules this section records for what HSS-AREQ6 to HSS-AREQ8 and the plan left
open are authoritative requirements, each marked "approved 2026-12-03 by the
operator". ✓ Approved 2026-12-05 by the operator (relayed by
session-search-mgr): `-word` is an exclusion, per session ("Exclusion" under
"Text operators"), replacing the rule left ☐ Proposed on 2026-12-03 that a
leading `-` on a word was a literal word. The details that subsection settles
under that rule are marked as design details; the one that needs an
operator's choice (a query of exclusions alone) is marked ☐ Proposed. The
section was proposed by the HSS2 implementation on 2026-12-02. Implemented:
the parser and the key catalogue (`crates/ah-search-query`) and the WebUI's
completion over the same catalogue
(`webui/shared/src/lib/session-search-query.ts`), and the CLI's reading of
the language ("The CLI (HSS3)" below). Not yet implemented: the
search backend, which waits for SDS30 (see the plan's "Ordering with SDS30").

The session search speaks the shared filter language of
[Encrypted-Chat-History-Database.md → "Filter language and advanced search in the history sidebar"](Encrypted-Chat-History-Database.md#-filter-language-and-advanced-search-in-the-history-sidebar)
and its
[2026-11-19 amendment](Encrypted-Chat-History-Database.md#filter-language-shortcuts).
It extends that language; it does not fork it. The tokenizer, the value
syntax, the sigils, `-` before a filter, the `?` key menu and the `?key:`
alias are the amendment's, unchanged. This section adds the session search's
keys, its scopes and its text operators.

### What the amendment's language lacks for session search

The language as the amendment leaves it, and what session search needs on
top:

| Area           | In the language today                                                                                                                                                                            | Session search needs                                                                                                                       |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------ |
| Keys           | History: `kind`, `provider`, `account`, `profile`, `origin`, `model`, `after`, `before`, `has`. Changes filter: `branch`, `agent`, `status`, `repo`, `milestone`, `path` (page-local substrings) | The scope keys of HSS-AREQ7 and `agent`, `host`, `repo`, `branch`, `cwd`, `tool`, `file`, `url`, `pr`, `role`, `source`, `since`           |
| Scope          | None: every key is a filter                                                                                                                                                                      | A scope key that may stand alone (`title:`) and narrows where the free text matches (HSS-AREQ7)                                            |
| `has:` values  | `citations`, `attachments`                                                                                                                                                                       | Also whether a session carries a pull request, a file, a tool call or a URL                                                                |
| Time           | `after:`, `before:` with `Nd`, `Nw`, `Nm`, `Ny`                                                                                                                                                  | `since:`, the same lower bound written the way people say it                                                                               |
| Free text      | Passed to the store unchanged (`q`); no syntax of its own                                                                                                                                        | The FTS5 store's operators, stated (phrases, `prefix*`), and an error for what the store does not run (regular expressions)                |
| Errors         | A code and the term's span, in UTF-16 code units, for the WebUI only                                                                                                                             | One error shape for the hub, the CLI and the WebUI that names the operator and its position                                                |
| Implementation | TypeScript only (`filter-language.ts`); the history REST route takes structured parameters and parses no user syntax                                                                             | A parser in Rust for the hub and the CLI (HSS-AREQ6), and one key catalogue that the `?` menu, the CLI's help and the parser all read from |
| `?` menu order | The box's keys in canonical order                                                                                                                                                                | Scope keys first (HSS-AREQ8)                                                                                                               |
| Sigils         | Each box maps `#`, `@`, `!` to its own keys                                                                                                                                                      | A mapping for the session search box                                                                                                       |

### Where the session-search language differs from the history filter language

The history box's language is `webui/shared/src/lib/history-query.ts`; this
language is the catalogue and `crates/ah-search-query`. The tokenizer, the
value syntax (quotes, comma alternatives), `?` and `?key:` are the same.
Everything else that differs:

| Area                 | History filter language                                                               | Session-search language                                                                                                                                                                                   |
| -------------------- | ------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Negation             | Only `-provider:`; any other `-key:` is `negation_unsupported`                        | Every filter key except the scopes, `role:` and the time keys (`-agent:`, `-host:`, `-kind:`, `-has:`, `-origin:`, …)                                                                                     |
| `@`                  | `provider:`                                                                           | `agent:`                                                                                                                                                                                                  |
| `#`                  | Free text                                                                             | `branch:`                                                                                                                                                                                                 |
| Keys                 | `kind`, `provider`, `account`, `profile`, `origin`, `model`, `after`, `before`, `has` | Those, and the scopes `title`, `session`, `content`, `issue`, `milestone`, and `agent`, `host`, `repo`, `branch`, `cwd`, `tool`, `file`, `url`, `pr`, `role`, `source`, `since`, and the order key `sort` |
| `has:` values        | `citations`, `attachments`                                                            | Also `pr`, `file`, `tool`, `url`                                                                                                                                                                          |
| `key:` with no value | Always `missing_value`                                                                | A scope key alone (`title:`) is valid; any other key is `missing_value`                                                                                                                                   |
| Time bounds          | `after:`, `before:`, each at most once                                                | Also `since:`, the same lower bound as `after:`; `after:` with `since:` is `single_value_key`                                                                                                             |
| Lower-cased values   | `provider:` and the enumerations                                                      | Also `agent:`, `host:`, `tool:` (the catalogue's `lowercase`)                                                                                                                                             |
| Free text            | Passed to the store unchanged; no syntax of its own                                   | Words, `"phrases"` and `prefix*` (`prefix_too_short` under 3 letters or digits); a word with an inner quote or an empty phrase is an error                                                                |
| `-` before free text | Part of the free text: `-draft` is the store's literal word `-draft`                  | An exclusion: `-draft`, `-"a phrase"`, `-prefix*`, `-https://…` drop every session the term matches anywhere ("Exclusion"); exclusions alone are `exclusion_only`                                         |
| Regular expressions  | Free text                                                                             | `regex_unsupported`, and the keys `regex:`, `regexp:`, `re:` get it instead of `unknown_key`                                                                                                              |
| URL-shaped terms     | `https://…` is the unknown key `https` (an error)                                     | Literal free text ("URLs are text"); `-https://…` is its exclusion                                                                                                                                        |
| `pr:` values         | No such key                                                                           | Checked: `123`, `owner/repo#123` or a pull request URL, else `invalid_value`                                                                                                                              |
| Error shape          | `code`, `message`, and the term's `start`/`end` in UTF-16                             | Also `operator` and its `position`; on the wire and in the CLI in characters (the WebUI keeps UTF-16)                                                                                                     |
| Who parses           | The WebUI only; the history route takes structured parameters                         | The Rust crate for the hub and the CLI (authoritative); the WebUI for completion                                                                                                                          |

### Terms

A query is a sequence of terms separated by whitespace outside double
quotes, split exactly as the shared language splits them (`splitTerms`:
inside quotes `\"` and `\\` are escapes; an unclosed quote runs to the end of
the query). Each term is one of:

- **Pending.** A lone `?`, or `?` and the start of a key (`?ti`): a key being
  chosen in the `?` menu. It is not a search term and not an error.
- **Scope.** A scope key and `:`, alone (`title:`) or followed by a text term
  (`title:flaky`, `title:"flaky test"`).
- **Filter.** An optional `-`, a key and `:`, and the key's value (`agent:codex`,
  `-host:home-pc`). A sigil stands for its key (below); `?key:` is `key:`.
- **Exclusion.** `-` and a text term that is not a filter (`-draft`,
  `-"wip commit"`, `-deploy*`, `-https://…`): see "Exclusion" under "Text
  operators".
- **Text.** Anything else: a word, a `"phrase"`, a `prefix*` or a URL.

A term is a scope or a filter when it is an optional `-`, a key (an ASCII
letter, then ASCII letters, digits or `_`) and `:`, after the shortcuts are
read, and it is not URL-shaped (below); this is the shared rule, so `12:30`
is text. Keys and enumerated values are case-insensitive.

**URLs are text.** _Decided 2026-12-03 by the manager_ (a URL must stay
searchable from the CLI: a PR URL finding its session is an FSA5 acceptance
case). A term is URL-shaped when it is a scheme (an ASCII letter, then ASCII
letters, digits, `+`, `.` or `-`, as in
[RFC 3986 §3.1](https://www.rfc-editor.org/rfc/rfc3986#section-3.1)),
then `://`, then at least one character, none of them a double quote. A
URL-shaped term is a literal free-text term, never a key: it parses unquoted,
is not split on `:`, is not checked for regular expressions, and its
canonical form is the term itself (`https://github.com/o/r/pull/1`,
`https://example.com/a?b=1#c`). The same shape after a scope key is that
scope's literal term (`content:https://…`). Near misses stay what they were:
`https:` alone, `https:/x` and `https://` are the unknown key `https`;
`?https://…` is not URL-shaped (it starts with `?`) and is the unknown key
too; `url:https://…` is the `url:` filter with that value. `-https://…` is
the exclusion of that URL ("Exclusion" under "Text operators"; _design
detail, 2026-12-05, amending the manager's 2026-12-03 decision above, which
listed `-https://…` among the near misses_: until then it was the unknown
key `-https:`, because a `-` on text had no meaning; an exclusion reads the term after its `-` as a
positive term, and a positive URL is text). `is_url_shaped` in `crates/ah-search-query` and `isUrlShaped` in
`session-search-query.ts` implement it, and the conformance fixtures hold the
cases.

`?key:value` parses exactly as `key:value`, and `-?key:value` as
`-key:value` (HSS-AREQ8). The canonical form of a sigil or `?key:` term is
`key:value`, as in the amendment.

### The key catalogue

One catalogue lists the keys. It is the order of the `?` menu: the scope keys
first (HSS-AREQ8), then the filters. Keys already in the shared language keep
the meaning the history search gives them.

| Key         | Sigil | Value                                                   | `-` | Items      | Matches                                                                                                |
| ----------- | ----- | ------------------------------------------------------- | --- | ---------- | ------------------------------------------------------------------------------------------------------ |
| `title`     |       | scope; optional text term                               | no  | sessions   | Session titles                                                                                         |
| `session`   |       | scope; optional text term                               | no  | sessions   | Session handles and ids                                                                                |
| `content`   |       | scope; optional text term                               | no  | sessions   | Session contents (the turns)                                                                           |
| `issue`     |       | scope; optional text term                               | no  | issues     | Issues (HSS8)                                                                                          |
| `milestone` |       | scope; optional text term                               | no  | milestones | Milestones (HSS8)                                                                                      |
| `agent`     | `@`   | name                                                    | yes | sessions   | The agent that ran the session (`claude-code`, `codex`), the hub's `agent` parameter                   |
| `host`      |       | name                                                    | yes | sessions   | The fleet host or device the session ran on                                                            |
| `repo`      |       | substring                                               | yes | all        | The repository's name or remote                                                                        |
| `branch`    | `#`   | substring                                               | yes | sessions   | The branch the session worked on                                                                       |
| `cwd`       |       | prefix                                                  | yes | sessions   | The session's working directory, as a path prefix                                                      |
| `model`     |       | prefix                                                  | yes | sessions   | A model id the session used, by prefix (the history's meaning)                                         |
| `tool`      |       | name                                                    | yes | sessions   | A tool the agent called (`Bash`, `Edit`, an MCP tool)                                                  |
| `file`      |       | substring                                               | yes | sessions   | A path the session read or changed                                                                     |
| `url`       |       | substring                                               | yes | sessions   | A URL the session fetched or cited                                                                     |
| `pr`        |       | pull request: `123`, `owner/repo#123` or its URL        | yes | sessions   | A pull request the session opened or worked on                                                         |
| `role`      |       | `user`, `assistant`, `tool`, `system`                   | no  | sessions   | The free text and `content:` terms match only in turns of these roles                                  |
| `source`    |       | `native`, `imported`, `chat`, `browser`                 | yes | sessions   | Recorded by Agent Harbor, imported from an agent's own files, a synced chat, a browser-automation chat |
| `has`       |       | `citations`, `attachments`, `pr`, `file`, `tool`, `url` | yes | sessions   | The history's two values, and sessions carrying any value of the key of that name                      |
| `after`     |       | date                                                    | no  | all        | Updated on or after the day (the history's meaning)                                                    |
| `before`    |       | date                                                    | no  | all        | Updated before the day (the history's meaning)                                                         |
| `since`     |       | date                                                    | no  | all        | The same bound as `after:`                                                                             |
| `kind`      |       | `coding`, `chat`                                        | yes | sessions   | The history's meaning                                                                                  |
| `provider`  |       | name                                                    | yes | sessions   | The history's meaning                                                                                  |
| `account`   |       | name                                                    | yes | sessions   | The history's meaning                                                                                  |
| `profile`   |       | name                                                    | yes | sessions   | The history's meaning                                                                                  |
| `origin`    |       | `human`, `ask`                                          | yes | sessions   | The history's meaning                                                                                  |
| `sort`      |       | `recent`                                                | no  | all        | Not a filter: asks for an order other than the default ranking (`recent`: most recently updated first) |

Value kinds:

- **name**: matched whole, case-insensitively. `agent`, `host`, `tool` and
  `provider` values are lower-cased when parsed; `account` and `profile` keep
  their spelling (the history's rule).
- **substring**, **prefix**: case-insensitive substring or prefix of the
  stored value.
- **enumeration**: one of the listed values; anything else is an
  `invalid_value` error.
- **date**: `YYYY-MM-DD`, or `Nd`, `Nw`, `Nm`, `Ny` (up to four digits), with
  the history's rules: the first instant of that local day in the asker's
  time zone; months and years clamp the day; years outside 1970 to 9999 are
  errors. One value per key, and one lower bound per query: a second
  `after:`, or `after:` with `since:`, is a `single_value_key` error.
- A filter value is matched literally: `*`, `.`, brackets and the other
  characters regular expressions use are ordinary characters in a value
  (`file:app/[id]/page.tsx`).

The rest of the shared value syntax applies unchanged: comma-separated values
of one key are alternatives; terms of different keys combine with AND;
repeating a key is the same as listing its values together; a value with
spaces is quoted; a value cannot contain a comma; an empty value or
alternative is a `missing_value` error.

_Approved 2026-12-03 by the operator:_ the sigils of the session search box are `@` for `agent` and `#`
for `branch`, the meanings the changes filter gives them. `!` stands for a
priority or status, which sessions do not have, so it is free text here.
`agent` and `provider` both exist: `agent:` is the coding agent of a
recorded session (the hub's `agent` parameter, `ah search --sessions
--agent`), `provider:` keeps the history's meaning (the chat service or
coding agent of a chat-history session).

_Approved 2026-12-03 by the operator:_ every filter key can be negated except the scopes, `role` and the
time keys; `-after:` would only restate `before:`. A negated key it does not
support is a `negation_unsupported` error.

_Approved 2026-12-03 by the operator:_ a filter on a key whose Items column is `sessions` finds only
sessions; issues and milestones carry only `repo` and the time keys.

_Approved 2026-12-03 by the operator:_ the default order of the hits is the
shared ranking of the FTS5 store that chat-history search and coding-session
search both use, specified by SDS30 (TODO: cite the SDS30 ranking section
and its commit once it lands; section pending). This language defines no
ranking. `sort:` exists only as an explicit override of that order:
`sort:recent` asks for the most recently updated first. It filters nothing,
cannot be negated, and a hub that cannot honour it refuses it; no client
sorts hits as a substitute (the CLI's rule, "The CLI (HSS3)").

_Approved 2026-12-03 by the operator:_ `since:` is the same lower bound as
`after:`, and a query that uses both is a `single_value_key` error (value
kind **date** above).

### Scopes

With no scope key, the free text searches every kind of item: session titles,
handles and contents, issues and milestones (HSS-AREQ7).

- A scope key alone (`title:`) narrows the search to that scope: the free
  text matches only there. Several scope keys are alternatives: `title:
issue: flaky` finds sessions whose title matches `flaky` and issues that
  match it.
- A scope key with a text term (`title:flaky`) adds that term, which must
  match in that scope. Scoped terms of one kind of item combine with AND:
  `title:flaky content:timeout` finds sessions whose title matches `flaky`
  and whose contents match `timeout`.
- A scope-only query (`issue:` alone) lists the newest items of that scope
  (HSS8).
- A scope key cannot be negated, and its text term follows the text rules
  below (it may be a phrase or a prefix, and it is checked for regular
  expressions).

_Approved 2026-12-03 by the operator:_ several scope keys are alternatives,
and scoped terms of one kind of item combine with AND, as the bullets above
say. `title:` alone is a complete, valid term, so the shortcut of
HSS-AREQ9 enters `title:` and the box is valid before anything else is
typed. A non-scope key alone (`agent:`) stays a `missing_value` error, as in
the shared language.

### Text operators

The text operators are exactly those the FTS5 store runs
([Encrypted-Chat-History-Database.md → "Query operators the FTS5 store supports"](Encrypted-Chat-History-Database.md#-dropping-the-blind-indices-sds30)),
and the exclusion, which the hub evaluates over the store ("Exclusion"
below, approved 2026-12-05):

| Written        | Means                                                                                                   |
| -------------- | ------------------------------------------------------------------------------------------------------- |
| `flaky test`   | Every word must match (implicit AND); words match stemmed (`running` finds `run`)                       |
| `"flaky test"` | A phrase; inside quotes `\"` and `\\` are escapes, and an unclosed quote runs to the end of the query   |
| `flak*`        | A prefix of at least 3 letters or digits; a shorter one is a `prefix_too_short` error                   |
| `archive`      | A term of 3 or more characters also matches inside words (identifiers, paths) through the trigram index |
| `-draft`       | An exclusion: drops every session that `draft` matches anywhere ("Exclusion" below)                     |

- **Not offered:** `OR`, `AND`, `NOT`, `NEAR` and parentheses. The store
  does not run them (SDS30 decided this for the store, and the plan follows
  it), so they are not operators of this language: they are words, read
  literally, as the store reads them. `-key:value` is a different thing from
  an exclusion: the shared language's negated filter, which keeps its
  meaning.
- A word with a `"` inside it (`foo"bar`), or text after a phrase's closing
  quote (`"foo"bar`), is an `invalid_value` error: quote a phrase as a whole.
- An empty phrase (`""`) is a `missing_value` error.
- Typo tolerance is a suggestion only, never a match (SDS30's table).

#### Exclusion

✓ Approved 2026-12-05 by the operator (relayed by session-search-mgr):
**`-word` is an exclusion, per session.** A query with `-word` drops every
session that contains the word anywhere, with all its hits. The hub
evaluates it: an FTS5 `NOT` within the column scope the query searches, and
a session-level anti-join (`session_id NOT IN (SELECT session_id FROM
<index> WHERE <index> MATCH word)`), with keyset cursors for paging so the
exclusion stays correct across pages. The parser and its AST implement it
now; the hub's evaluation is backend work after SDS30 (the plan's HSS2
deliverables).

The rest of this subsection is _design detail, 2026-12-05_, written by the
implementation under that rule; none of it is the operator's words.

- **Which terms take `-`.** Every free-text term: a word (`-draft`), a
  phrase (`-"wip commit"`), a prefix (`-deploy*`) and a URL
  (`-https://github.com/o/r/pull/1`). The term after the `-` is read exactly
  as the same term without it (the rules above and "Regular expressions are
  rejected" apply to it), and it matches as it would: stemmed, as a phrase,
  as a prefix, and, from 3 characters, inside words through the trigram
  index. So `draft` and `-draft` split the sessions in two: a session the
  query `draft` would find is one `-draft` drops.
- **What is dropped.** A session that the excluded term matches anywhere in
  it (title, handle, turns), with all its hits, whatever scope keys the
  query names: a scope narrows where the positive text matches, not what an
  exclusion looks at. An issue or a milestone is dropped when the term
  matches anywhere in it. Excluded terms combine with OR: `-a -b` drops a
  session holding either. A repeated exclusion is one.
- **`-key:` is unchanged.** `-` before a key is the shared language's
  negated filter (`-host:home-pc`), and a sigil keeps its meaning
  (`-@codex` is `-agent:codex`). `-` before something that reads as a key
  is still a key: `-colour:x` is `unknown_key`, `-title:x` is
  `negation_unsupported` (scopes cannot be negated, approved 2026-12-03),
  and `-regexp:x` is `regex_unsupported`. `-12:30` is not a key, so it is
  the exclusion of `12:30`.
- **A scope's term cannot be excluded.** `title:-draft` is
  `negation_unsupported` with the operator `-` at its position: an exclusion
  drops a session that holds the term anywhere, so it is written outside the
  scope (`title: -draft` or `title:flaky -draft`).
- **Edge cases.** A bare `-` is `missing_value` (operator `-`). `--force`
  is `invalid_value` (operator `--`): one `-` excludes, and text that starts
  with `-` is quoted to be searched for (`"--force"`). `-OR`, `-NOT` and the
  other literal words are the exclusion of that word. A regex-shaped
  excluded term is `regex_unsupported` at the construct (`-fix.*test`,
  operator `.*`), as the term would be without the `-`; `-"a|b"` is the
  exclusion of that phrase. `-ab*` is `prefix_too_short` at the `*`.
- **In the AST.** An exclusion is its own term kind (`TermKind::Exclusion`
  in the crate, `type: 'exclusion'` in the WebUI and the conformance
  fixtures) holding the text term without the `-`, and the structured query
  lists them in `excluded`, never in `text`. Its canonical form is the term
  as typed (`-draft`), so it round-trips.
- ☐ Proposed (the operator's decision does not settle it): **a query of
  exclusions alone is an error.** An exclusion narrows what the rest of the
  query selects; it selects nothing itself. A query whose only terms are
  exclusions (pending `?` terms aside), such as `-draft`, is the error
  `exclusion_only`, reported on each exclusion at its `-`. A query with an
  exclusion and any positive text term, scope key or filter is valid:
  `flaky -draft`, `agent:codex -draft`, `title: -draft`. Why: `-draft` alone
  means "every session but those", a scan of the whole index whose answer is
  rarely what was meant, and lifting the error later breaks no query, where
  adding it later would. The other reading, which the operator may choose
  instead: an exclusion alone lists the newest sessions without the term, as
  a scope key alone lists the newest items of its scope (HSS8), paged by the
  same keyset cursors.

### Regular expressions are rejected

_Approved 2026-12-03 by the operator:_ a regex-shaped term is rejected with
its position, and quoting a term makes it literal, as this subsection
specifies.

The language has no regular-expression operator, and the store has none
(SDS30). A text term (free text or a scope's term) that looks like a regular
expression is a `regex_unsupported` error that names the construct and its
position, so a person or an agent learns at once that it will not run. The
constructs, checked left to right:

| Construct                                                                                                                                  | Example        |
| ------------------------------------------------------------------------------------------------------------------------------------------ | -------------- |
| A term `/…/` with optional flags (`g`, `i`, `m`, `s`, `u`, `y`) and any of `.` `*` `+` `?` `(` `)` `[` `]` `{` `}` `\|` `\` `^` `$` inside | `/fix.*test/i` |
| `.*`, `.+`, `.?`                                                                                                                           | `fix.*test`    |
| `\d`, `\w`, `\s`, `\b` (and upper case)                                                                                                    | `issue\d+`     |
| `[…]` holding a range (`a-z`), or starting with `^`, or followed by `*`, `+`, `?`, `{`                                                     | `[0-9]`        |
| `\|` anywhere                                                                                                                              | `foo\|bar`     |
| `(?`                                                                                                                                       | `(?i)foo`      |
| `^` starting the term                                                                                                                      | `^Error`       |
| `$` ending the term after another character                                                                                                | `failed$`      |
| `{n}`, `{n,}`, `{n,m}` after a character                                                                                                   | `a{3}`         |
| The keys `regex:`, `regexp:`, `re:`                                                                                                        | `re:foo`       |

- A quoted phrase is never checked: `"a|b"` searches for the text. The error's
  message says so.
- A slash-delimited term whose inside has none of these characters
  (`/usr/lib/`) is a path, not a regular expression.
- Filter values are not checked; they are literal (above).
- A URL-shaped term is not checked either; it is literal text ("URLs are
  text" under "Terms").

### Errors

Every error has one shape, in the hub's responses, the CLI's machine-readable
output and the WebUI:

| Field          | Meaning                                                                                                                                                                                    |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `code`         | One of the codes below                                                                                                                                                                     |
| `operator`     | The construct at fault as typed: `foo:` for an unknown key, `-role:` for a negation, `.*` or `/…/` for a regular expression, `*` for a short prefix, `"` for a quote, `-` for an exclusion |
| `position`     | Where the operator starts                                                                                                                                                                  |
| `start`, `end` | The whole term, for underlining                                                                                                                                                            |
| `message`      | One line for people                                                                                                                                                                        |

Positions are zero-based offsets counted in Unicode scalar values (characters)
on the wire and in the CLI; `end` is exclusive. The WebUI counts the same
positions in UTF-16 code units, as the DOM does; the Rust API also exposes
byte offsets.

| Code                   | When                                                                               |
| ---------------------- | ---------------------------------------------------------------------------------- |
| `unknown_key`          | `key:` names no key of the catalogue                                               |
| `invalid_value`        | A value its key does not accept; a stray or inner quote; `--word`                  |
| `missing_value`        | `key:` with nothing after it (not a scope), an empty alternative, `""`, a bare `-` |
| `unterminated_quote`   | A filter value's quote is not closed                                               |
| `negation_unsupported` | `-` before a key that cannot be negated, or before a scope's term                  |
| `single_value_key`     | A second lower or upper time bound, or a comma list of dates                       |
| `regex_unsupported`    | A regular-expression construct (above)                                             |
| `prefix_too_short`     | `ab*`: a prefix of fewer than 3 letters or digits                                  |
| `exclusion_only`       | A query of exclusions alone (☐ Proposed, "Exclusion")                              |

An error does not silently become free text. The WebUI box underlines the
term and runs the search with the valid terms, as the history box does; the
hub and the CLI reject a query with any error and report every error.

### One parser, one catalogue

_Approved 2026-12-03 by the operator:_ the hub and the CLI parse with one Rust crate,
`crates/ah-search-query`, and that parse is authoritative. The WebUI reads
the same catalogue file and parses only for completion and underlining, kept
in line by the shared conformance fixtures. No WebAssembly toolchain is added
to the build.

- **The catalogue's single source** is the JSON file
  `webui/shared/src/lib/session-search-catalogue.json`: the keys in `?` menu
  order (scope keys first), their sigils, descriptions, value kinds and
  enumerations, scope-ness, negation, the items they apply to and the time
  bound of each date key, and the keys that ask for a regular expression.
  The crate embeds it (`include_str!`) and the WebUI imports it, so the `?`
  menu, its descriptions and the parser read the same bytes and cannot
  drift. The crate's tests check the file (`embedded_catalogue_parses`,
  `scope_keys_come_first_in_menu_order`,
  `keys_are_unique_lower_case_and_well_formed`).
- **The grammar** is the shared language's. The WebUI parses for completion
  and underlining with the shared TypeScript tokenizer and
  `session-search-query.ts`; the hub's parse is authoritative, and the WebUI
  sends the query text. The conformance fixtures
  `crates/ah-search-query/tests/fixtures/session_query_conformance.json` hold
  queries with their expected terms, values, canonical forms and errors; the
  Rust test `conformance_fixtures_parse_as_expected` and the vitest suite
  `session-search-query.test.ts` both run every fixture, so the two readings
  cannot drift apart unnoticed.
- **Why not WebAssembly.** The repository has no WebAssembly pipeline (no
  `wasm32` target and no WebAssembly bindings or packaging tool); adding one widens the build
  of every WebUI package for a parser of a few hundred lines. The plan's other
  option, a catalogue the hub serves, is met at build time instead: the WebUI
  bundle and the parser ship from the same revision and the same file, so no
  request is needed to learn the keys.
- **The crate's API.** `parse` returns every term with its span and any errors
  (for completion and highlighting); `SessionQuery::parse` returns the
  structured query (scopes, scoped and free text terms, the excluded terms,
  filters with negation, the time bounds) or all the errors, which `QueryErrors::reports` gives in
  the wire shape above. A date stays a calendar value (`2026-10-01` or `7d`)
  until the caller resolves it against its own today and time zone
  (`DateValue::day`). The crate depends on no store, so `ah-rest-server` and
  `ah-cli` can both use it.
- _Observed by:_ the crate's unit tests (every key, every sigil, `?key:` ≡
  `key:`, relative times, quoting, regular expressions, unknown keys, empty
  values, error positions, Unicode), the conformance fixtures in Rust and in
  vitest, and the HSS2 operator matrix against a seeded index (pending the
  backend).

## The CLI (HSS3)

✓ Decided 2026-12-03 by the manager: what HSS-AREQ6 leaves to the
implementation, written by the HSS3 implementation the same day. Each choice
is marked "decided 2026-12-03 by the manager"; none records an operator
choice. Implemented on the client only, in
`crates/ah-cli/src/session_search_query.rs` (the query's reading and what is
sent) and `crates/ah-cli/src/session_search_cmd.rs` (output, exit status,
resume hand-off). The hub reading the language is backend work after SDS30.
The command's reference is [CLI/search.md](CLI/search.md).

### The client parses first

- `ah search --sessions <query>` and `ah session show <id> --around <query>`
  parse the query with `crates/ah-search-query` before they ask the hub. A
  query with an error is refused with every error, in the shape of "Errors"
  above, and the hub is not asked.
- `?key:` is `key:`, and a sigil is its key, as the parser reads them.
- `--agent <a>` is the operator `agent:<a>`, appended to the query, so the
  parser checks the flag's value as it checks the operator's, and an error in
  it is reported at its position in the query the command prints. A value
  with whitespace, a quote or a backslash is quoted; a comma stays the
  language's list of alternatives.
- _Decided 2026-12-03 by the manager:_ `--server` is not an operator. It names the hub that is asked,
  not a property of the sessions; `host:` filters by the host a session ran
  on. The other flags (`--limit`, `--format`, `--count`, `--ids-only`) shape
  the output. No flag stands for any other key yet.
- _Decided 2026-12-03 by the manager:_ a pending term (`?`, `?ti`) is the `incomplete_key` error in
  the CLI. The WebUI shows a menu for it; a command line has none, and
  dropping the term would search for less than was typed.

### What is sent, and what is refused

`GET /api/v1/search/sessions` serves `q`, read as plain words, and `agent`. `GET /api/v1/sessions/{id}/excerpt` serves
`around`, read the same way.

- The free-text words and URLs, one space apart in the order typed, are
  sent as `q` (`around` for the excerpt). A URL goes as typed: today's hub
  matches it as text, as FSA5 does.
- An `agent:` filter with one value, not negated, is sent as `agent`. The
  same value twice is one filter.
- _Decided 2026-12-03 by the manager:_ every other operator is refused by the CLI with the code
  `not_served`, naming the operator and its position, and the hub is not
  asked: a scope key, any other filter key, `-agent:`, two different
  `agent:` values, a time key, `sort:`, a quoted phrase, a `prefix*` and an
  exclusion (`-draft`, operator `-` at its position; sent in `q` it would
  search for the word it excludes). Dropping such
  an operator would search for something other than what was asked; sending
  it in `q` would too, because the hub reads `q` as plain words (a phrase
  becomes its words, `flak*` the word `flak`); and filtering the hub's hits
  on the client would pass for the backend while seeing only one page of
  hits. When the hub learns an operator, it moves into the CLI's table of
  what the hub serves (`HubCapabilities`), and nothing else changes.
- A query whose only terms are served filters (`agent:codex` alone) is
  `not_served` on that filter: the hub needs words to search.
- `ah session show --around` takes plain words only; any operator is
  `not_served` there.

The CLI's codes, beside the parser's:

| Code             | When                                                                |
| ---------------- | ------------------------------------------------------------------- |
| `not_served`     | An operator of the language that the hub does not serve yet (above) |
| `incomplete_key` | A pending `?` term                                                  |
| `missing_query`  | No term at all; no position                                         |
| `request_failed` | The request failed (transport or server); no position               |

### Output and exit status

- _Decided 2026-12-03 by the manager:_ the machine-readable forms are `--format json` (one document)
  and `--format jsonl` (a `hit` record per hit, then a `summary` record), each
  carrying `schema_version` (1). A hit is the hub's hit
  ([Federated-Session-Search.md](Federated-Session-Search.md) §5) with
  `resume_command` added. Adding a field keeps the version; removing a field
  or changing its meaning raises it. The fields are listed in
  [CLI/search.md](CLI/search.md), "Session search output".
- The hits are printed in the hub's order; the CLI never re-sorts or
  re-ranks them. The default order is the shared ranking of the FTS5 store
  that chat-history search and coding-session search both use, specified by
  SDS30 (TODO: cite the SDS30 ranking section and its commit once it lands;
  section pending). This spec defines no ranking of its own. A different
  order is asked for only with the `sort:` key (below), never by a flag.
- `score` is exposed as the hub gives it, and it is not comparable across
  hubs or backends: SQLite and PostgreSQL rank over different candidate sets
  and give the same hits different scores
  (`../issues/2026-12-01-history-search-scores-differ-between-sqlite-and-postgresql-because-bm25-ranks-over-different-candidate-sets.org`). It is not
  comparable across queries either.
- _Decided 2026-12-03 by the manager:_ exit status 0 when the search found sessions, 3 when it found
  none, 2 for a refused query or a misuse of the flags, 1 for a failed
  request. 2 is clap's usage status, and 3 for "nothing found" is the
  convention of `ah fleet`'s remedies; 1 stays every other `ah` failure.
  `ah session show --around` exits 3 when nothing in the session matches.
- `--count` prints the number of hits, `--ids-only` the session ids; under
  `--format json|jsonl` each is one object. A count counts one response:
  without `--limit` it asks for the hub's maximum (100), and `truncated`
  says that more sessions were candidates.

### Help and the resume hand-off

- `ah search --help-query` prints the language: the grammar, the key table
  generated from the catalogue (key, sigil, negation, value, description, in
  `?` menu order), the constructs the language does not have, and examples
  that the crate's tests parse (`ah_search_query::help`), then what the hub
  serves today, read from the same table the CLI refuses by. Neither part
  can drift from the parser.
- The agents' one-page guide is
  [`ah-lib/skills/Session-Search.md`](../ah-lib/skills/Session-Search.md).
- Each hit carries the command that continues it (Fleet-Session-Archive.md
  §5, FSA7): `ah session resume [--server <s>] <id> --agent <agent>` for a
  Claude Code or Codex session the hub holds, `ah session resume --native
<agent>:<id> --executor <node> --non-interactive --message '<next turn>'`
  for a resumable native session found in place, and none for another
  agent. The table prints it as a `resume:` line, the JSON forms as
  `resume_command`, and `ah session show --around` as its last line. It never
  carries a credential.
- _Observed by:_ the unit tests of `session_search_query.rs` and
  `ah_search_query::help`, and the CLI tests of
  `crates/ah-cli/tests/session_search_server.rs` (refused queries with their
  positions, `--help-query`, flag ≡ operator, each output form's fields,
  `--count`, `--ids-only`, exit statuses, the resume command) against a real
  server. The HSS3 operator test end to end waits for the backend.
