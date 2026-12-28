---
title: Hub-Synced Session Search
status: Draft
last_updated: 2026-12-08
---

# Hub-Synced Session Search

Authoritative requirements (operator, 2026-11-17 to 2026-12-08) for searching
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

## HSS-AREQ10: The hub joins the history vault as a device

Operator decision, 2026-12-08: the hub joins the history vault as a device. It
opens sealed `AHH1` bundles of format version 2 with the vault's keys and
indexes the chats in plaintext, as it indexes coding sessions.

- The hub holds the vault's identity keys, so it can read every chat synced to
  it. Its stores search plaintext (SDS-AREQ13), so a chat the hub could not
  read could not be searched there.
- At rest the synced chats are protected only by the hub's disk encryption
  (LUKS2 under HA). On a SQLite hub `history.sqlite` is also page-encrypted,
  under a history key the hub loads itself, so no key the hub lacks protects
  them.
- A bundle of another vault is refused, and so is any bundle while the hub's
  vault is locked or the hub has none. Nothing is written.
- The custody this gives the hub is recorded with the other key holders:
  [Sensitive-Data-Sources.md → "Who holds the history vault's keys"](Sensitive-Data-Sources.md#who-holds-the-history-vaults-keys),
  and Encrypted-Chat-History-Database.md, "Moving history between devices"
  and "Who loads the daemon key". A database key needs an escrow outside its
  directory before any at-rest conversion
  ([SDS-AREQ15](Encrypted-Chat-History-Database.md#sds-areq15-a-database-key-is-escrowed-outside-its-databases-directory-before-a-conversion-runs)).
- _Approved 2026-12-08 by ZK (does the hub join the history vault as a
  device)._
- _Observed by:_ the HSS6 tests `chat_sync_idempotence` (the hub opens the
  bundles and indexes their chats) and
  `chat_import_route_refuses_another_vaults_bundle` (another vault's bundle
  and a locked vault are refused, and nothing is written).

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

## On-demand chat sync and browser-automation chats (HSS6)

_Approved 2026-12-08 by session-search-mgr (design; fsa-mgr may object); the
hub's custody is operator decision HSS-AREQ10._

Serves: HSS-AREQ1, HSS-AREQ3, HSS-AREQ4, HSS-AREQ7, HSS-AREQ10. The plan is
HSS6 in
[the milestones file](../milestones/2026-11-23-Hub-Synced-Session-Search.milestones.org).
Four pieces: the device's `ah chat-history sync`, the hub's ingestion route it
writes through, the indexing of chats that Agent Harbor's own browser
automation creates, and the `source:` key on the hub. The choices the design
made are listed under "Decisions" at the end, with who made them.

### What the hub can and cannot see

_Approved 2026-12-08 by ZK (does the hub join the history vault as a device);
HSS-AREQ10._

- A chat travels to the hub only as an `AHH1` bundle of format version 2
  ([Encrypted-Chat-History-Database.md → "Moving history between devices"](Encrypted-Chat-History-Database.md#-moving-history-between-devices-ah-chat-history-export--import)):
  its entries are sealed under a data key wrapped to the vault's identity
  X25519 key and signed with the vault's identity Ed25519 key. The request
  body holds nothing else, so a proxy, a TLS terminator or a request log sees
  sealed bytes only. No route takes a chat in the clear.
- The hub indexes only what it can read. The FTS5 store and the PostgreSQL
  content store search plaintext (SDS-AREQ13; "The PostgreSQL content store"
  in [Encrypted-Chat-History-Database.md → "Tenant-scoped history (FSA12)"](Encrypted-Chat-History-Database.md#-tenant-scoped-history-fsa12)),
  and SDS30 drops the blind index, the only structure that matched text it
  could not read. So the hub is a device of the same vault (HSS-AREQ10): it
  opens each bundle with the vault's identity keys, as
  `ah chat-history import` does on any device, and it can read every chat
  synced to it.
- A hub of another vault, or one whose vault is locked or absent, indexes
  nothing: the route answers `wrong-recipient`, `unknown-source`,
  `vault-locked` or `no-vault` and writes nothing. There is no weaker path.
- At rest on the hub, a chat is what the store keeps of any chat, and it is
  protected only by encryption the hub itself unlocks: on a single-owner
  PostgreSQL hub a `conversations` row whose words are in the clear, under
  the encrypted volume (LUKS2 under HA; Encrypted-Chat-History-Database.md,
  "A single-owner hub on PostgreSQL serves them", "At rest"); on a SQLite hub a
  row of the page-encrypted `history.sqlite`, under the history key the hub
  loads, on the hub's encrypted disk.

### `ah chat-history sync`

_Approved 2026-12-08 by session-search-mgr (design; fsa-mgr may object)._

Serves: HSS-AREQ3. The command's page is
[CLI/chat-history.md → "ah chat-history sync"](CLI/chat-history.md#ah-chat-history-sync).
The device pushes: it seals the bundles and posts them to the hub (Decision
1).

- **What it sends.** The chats of the device's chat-session store that
  export selects (human chat sessions: backfilled or imported), and the
  browser-automation chats below (`origin_kind = agent_ask` with a provider
  conversation id), narrowed by `--service` and `--browser-profile` as export
  narrows them. Coding sessions never travel this way; they reach the hub
  through `ah session import --upload`
  ([Fleet-Session-Archive.md §3](Fleet-Session-Archive.md#3-import-flow)).
- **Which hub.** `--server <name>`, else `[import] server`, else the default
  enrollment's server: the resolution of `ah session import --upload`
  (Fleet-Session-Archive.md §3, "Authentication"). With none, the command
  fails `no-hub` and sends nothing. It presents the credential that command
  presents (Decision 2).
- **What has already been sent.** The device keeps, per hub, which chats the
  hub has acknowledged and as of which local write:

  | Column           | Meaning                                                                         |
  | ---------------- | ------------------------------------------------------------------------------- |
  | `hub_url`        | The hub's base URL, normalized                                                  |
  | `org_id`         | The device store's tenant (tenant zero)                                         |
  | `owner_user_id`  | The device store's member (`''`)                                                |
  | `session_id`     | The chat's session id                                                           |
  | `acked_write_at` | The chat's `last_synced_at` (its local write time) when the hub acknowledged it |
  | `acked_decision` | The hub's decision: `inserted`, `updated` or a skip reason                      |

  The table, `chat_hub_acks`, lives beside the sync-state tables in
  `daemon.sqlite`, keyed `(hub_url, org_id, owner_user_id, session_id)`. A
  chat is sent when it has no row for the hub or its `last_synced_at`
  differs from `acked_write_at`, earlier or later. _Decided 2026-12-21._ `last_synced_at` is wall-clock time,
  which steps back on an NTP correction or a VM resume, so a later write can
  carry an earlier stamp; the hub's import rules still decide each resent
  entry, so a resend is harmless. `--all` sends every selected chat. A row
  is written only from a hub response, after the batch it belongs to
  returns; an `account-conflict` skip is not acknowledged, so it is reported
  again on every run until it is resolved.

- **Batches.** The chats to send are sealed into bundles of at most 32 MiB
  each (an entry larger than that goes alone; an entry is at most 64 MiB
  uncompressed, the store's limit). Each bundle is one request to the
  ingestion route, verified and imported on its own. A failed batch stops
  the run; the batches before it are acknowledged, and the next run sends
  the rest.
- **A chat that cannot travel.** A local chat that fails the bundle's entry
  checks (`bad-entry`), is over the entry limit, or does not decode is
  skipped: the other chats are sent, no acknowledgement is written for it,
  so it is reported again on every run (as an `account-conflict` skip is),
  and the report names it with its session id and the reason (`--json`:
  `skippedLocally`; the text: `skipped locally=N` and a line per chat). The
  run exits 0 when nothing else failed. _Decided 2026-12-21._ One bad chat must not keep every chat after it, in session id
  order, off the hub. A store that cannot be read, a missing history key, or
  a chat that does not decrypt is not one chat's fault: it fails the run
  `store-error`. Every chat is sealed under the one history key, so a wrong
  key would otherwise skip them all and exit 0. The chats already loaded for
  the batch being built are sent and acknowledged before the run stops, as
  the batches before a failed batch are.
- **Idempotence.** It holds at two levels. The acknowledgements make a second
  run send nothing that the hub has. And the hub decides every entry by the
  import rules (inserted, updated, or skipped as `unchanged`, `older`,
  `kept-captured`, `account-conflict`), matching a stored chat by
  `(provider, account_key, provider_conversation_id)`
  ([Chat-History-Sync-State.md §4.1, §6.4](Chat-History-Sync-State.md#64-writes-that-cannot-create-duplicates)),
  so a resent chat, a chat sent from two devices, or `--all` creates no
  second entry and changes no stored row.
- `--dry-run` sends each batch with `dry_run=true`, reports the hub's
  decisions and records no acknowledgement.

What the bullets above leave to the implementation. _Decided 2026-12-18._
Implemented in
`crates/ah-cli/src/chat_history_hub_sync.rs`,
`crates/ah-local-db/src/chat_history/hub_acks.rs` and migration
`20261218120000_chat_hub_acks`.

- **The normalized hub URL.** `hub_url` is the hub's origin: the scheme
  (`http` or `https`), the host in lower case and the port, the scheme's
  default port dropped, with no path and no trailing slash
  (`HTTPS://Hub.Example:443/` is `https://hub.example`). The route is
  addressed from the origin, so two spellings of one origin are one hub.
- **The table** comes from the migration `20261218120000_chat_hub_acks`
  of `daemon.sqlite` (SQLite); the chat-history store's open does not create
  it. The PostgreSQL twin of that version changes nothing (both backends
  move together, [Database-Migrations.md](../docs/Database-Migrations.md)
  rule 4), so a PostgreSQL database never has the table, and the store
  refuses it there: a hub sends no chats to another hub. It is not one of
  the seven sync-state tables of FSA12, which a hosted server keeps under
  row security.
- **The write time acknowledged** is the chat's `last_synced_at` as read
  when the chats are listed at the start of the run (`''` for a row that
  has none). A chat written again while the run is sending has another one,
  so the next run sends it. _Decided 2026-12-21._ The
  selection and the acknowledgement use the one reading, so a write made
  after the listing is never acknowledged without being sent.
- **How a batch is sized.** Each chat's frame is measured by sealing its
  entry once under a throwaway key (the sealed length does not depend on the
  key), and a chat joins the current batch while the frames stay within
  32 MiB less the largest header and signature a bundle has, so a bundle is
  at most 32 MiB; a chat whose frame is larger goes in a bundle alone. The
  chats are taken in session id order, and each batch is sent as soon as it
  is complete. The internal test hook `_AH_TEST_CHAT_SYNC_BATCH_BYTES` lowers
  the 32 MiB (never raises it), so a test splits a few small chats into
  several batches.
- **The hub's answer.** A batch is acknowledged only from a `200` whose
  report decides every chat of the batch, and only those, once each, with a
  decision of the route's contract, and whose `dryRun` is the one asked
  for. Any other answer fails the batch `request-failed`, and nothing of it
  is acknowledged.
- **The request limit.** A batch the hub's request limit refuses (`429`)
  ends the run as `rate-limited`. The error reports the hub's `Retry-After`
  as the hub sent it (delay-seconds or an HTTP-date): in its message, and
  as `retryAfter` in the `--json` error object; a `429` without the header
  has neither. The sync does not wait it out, since a batch is up to
  32 MiB and a run sends few of them. The next run sends the rest.
- **A hub without a credential.** A named hub this device has no
  credential for (none configured, and no enrollment connects to it) fails
  `unauthorized`, before anything is sent. When the enrollment daemon
  issues no token for the enrollment that connects to the hub, the run fails
  `request-failed`, before anything is sent; `unauthorized` stays for a hub
  with no credential and for a hub's `401` or `403`. _Decided 2026-12-21._ The credential exists; the request for
  it failed, and running again may succeed. The same holds when the hub
  refuses the credential during a run and it cannot be renewed: a stored
  login whose refresh is refused is `unauthorized`, an enrollment whose
  daemon issues no new token is `request-failed`.
- **The time limit of a batch** is 10 minutes, from connecting to the end of
  the hub's answer; past it the batch fails as a hub that could not be
  reached. The next run sends the batch again, and the hub answers
  `unchanged` for each chat it had already written.
- **A hub URL that does not parse** (the configured or enrolled URL is not
  an `http` or `https` URL with a host) fails `invalid-argument`, before
  anything is sent, not `no-hub`: a hub is named, and its URL is wrong.
  _Decided 2026-12-21._ `no-hub` means no hub is named
  or configured.
- **The hub in the report** (`hub`, and the text's "to hub …") is the
  server named (`--server`, else `[import] server`), else the default
  enrollment's name.

### The ingestion route

_Approved 2026-12-08 by session-search-mgr (design; fsa-mgr may object). The
`501` on a multi-tenant server and the per-org, per-owner store are accepted
by fsa-mgr._

Serves: HSS-AREQ1, HSS-AREQ3, HSS-AREQ4, HSS-AREQ10.

```text
POST /api/v1/chat-history/import[?dry_run=true]
Content-Type: application/vnd.agent-harbor.ahh
X-AH-Device-Id: <the sending device's id>
Body: one AHH1 bundle, format version 2, at most 80 MiB
```

- **Where it lives.** The route has a handler module of its own,
  `crates/ah-rest-server/src/handlers/chat_history_import.rs`, never
  `handlers/sessions.rs`. It shares the bundle import with
  `ah chat-history import` and nothing with the session-import handlers but
  the request limiter.
- **The credential** (Decision 2). On a single-user hub the route admits the
  credential `ah session import --upload` presents: the API key the client
  is configured with for that hub, or the enrollment's token
  (Fleet-Session-Archive.md §3, "Authentication") carrying the
  `chat_history_import` scope, which admits this route and no other. A
  session capability token is refused `403`, whatever else it may read: an
  agent session must not write into the owner's chat history. An `ah ask`
  inside a session sends its chat with the daemon's credential, never the
  session's.
- **A hub without REST authentication** answers `401` to an `ApiKey` or
  `Bearer` credential: with no REST authentication configured, such a
  credential cannot be verified. Only the enrollment's token, whose signature
  the hub checks, is admitted there. The session-import routes accept an
  unauthenticated request on such a hub; this route never does, because it
  unlocks the vault. _Decided (session-search-mgr, 2026-12-08)._
- **The media type.** The body is sent as
  `application/vnd.agent-harbor.ahh`. The route compares the media type's
  essence, its type and subtype, without regard to ASCII case, which
  [RFC 9110 §8.3.1](https://www.rfc-editor.org/rfc/rfc9110#section-8.3.1)
  makes insignificant, and ignores its parameters (`; charset=binary` is
  accepted). A request without `Content-Type`, or with any other media type,
  is refused `415` `unsupported-media-type` before its body is read.
  _Decided (session-search-mgr, 2026-12-08)._
- **The request limit.** 120 requests a minute per device or per
  credential, with a backstop of 600 a minute, in the route's own buckets:
  a host's session imports never use up its chat imports, nor the reverse.
  The limiter is the session-import routes' (Fleet-Session-Archive.md §3,
  "Request limits of the import routes"), so the buckets are counted as
  theirs are. An enrollment token is counted per executor it was issued to.
  The owner's credential is counted per device its `X-AH-Device-Id` header
  names, and in the tenant's backstop; without the header, in the tenant's
  unknown device, which is the backstop's size. _Decided (session-search-mgr,
  2026-12-08)._
- **Order of checks.** The route checks, and answers the first failure:
  1. the deployment: a multi-tenant server answers `501` `not-served`
     before it reads the body or the credential, as it refuses chat import
     in the store ("The chat-session seam on PostgreSQL");
  2. the credential (above), then the request limit (above);
  3. the media type (`415` `unsupported-media-type`), then the size (`413`
     `too-large`, from `Content-Length` before any byte is read, else as the
     body grows past 80 MiB), then the bundle's structure;
  4. the hub's vault: `503` `no-vault` when the hub has none. This comes
     before the recipient and signer check because that check needs the
     vault's public keys, which are read without an unlock;
  5. the bundle's recipient, signer and signature, then the hub's vault
     unlock, the data key and every entry: the import's checks, with the
     same codes. The vault is unlocked only after the signature
     verifies, and is locked again as soon as the data key is unwrapped,
     before any entry is opened or written
     (`ChatHistoryVault::unwrap_data_key`,
     `crates/ah-rest-server/src/handlers/chat_history_import.rs`);
  6. the store: `503` `history-key-missing` when a SQLite hub cannot load
     its history master key, `503` `index-opening` while a SQLite hub's
     history index is still opening (the first open after an upgrade
     migrates the legacy history, which can take minutes or hours), and
     `500` `store-error` when the store fails in any other way. A PostgreSQL
     hub has neither `503`: it seals nothing under a master key and has no
     history file to open. _Decided (session-search-mgr, 2026-12-08)._
- **Scope.** The store is opened for the request's tenant and member, as
  every chat-history route opens it (`open_session_store_for_tenant`): tenant
  zero's one member on a SQLite hub, the owner principal `single-user` on a
  single-owner PostgreSQL hub. Every statement names both (FSA12).
- **Write.** The verified bundle is imported by the bundle import
  (`import_bundle_into`): every entry decided before any write, then each
  inserted or updated entry written through the upsert, which decides it
  again in its own write transaction. Each write indexes the chat in the
  store's FTS5 or `tsvector` index as any chat write does, so the chat is
  searchable when the response returns. The index and its ranking are
  SDS30's; the route adds none.
- **Response `200`.** The import report, in the JSON form of
  `ah chat-history import --json` without `file`: `dryRun`, `sourceDevice`,
  `recipientDevice`, `createdAt`, `sessionCount`, `inserted`, `updated`,
  `skipped` with its four reasons, and `sessions` with each session's
  `action` and `reason`; and `uploader`, who sent the bundle ("How a device
  obtains the import token", "The uploader is recorded"), an object whose
  `kind` says which credential it was:
  - `{"kind": "enrollment", "executorId"}`: an enrollment's
    `chat_history_import` token, and the executor id it carries;
  - `{"kind": "api-key", "principal", "keyName"?}`: the owner's API key.
    `principal` is the user a per-user key (`[auth.api_keys]`) attributes
    requests to, else the deployment owner `single-user`; `keyName` is the
    client name of a named key, absent otherwise;
  - `{"kind": "login-session", "principal", "keyName"?}`: a login session
    (`ah login`, a `Bearer` token). `principal` is its subject; `keyName` is
    the named key it was exchanged for, absent otherwise.

  Amended in HSS6 step 2: the field the uploader bullet below requires.
  _Decided (session-search-mgr, 2026-12-09)._

- **Errors.** The route's own refusals have the body
  `{"error": {"code", "message"}}`, with the codes of the import
  ([CLI/chat-history.md → "Errors"](CLI/chat-history.md#errors)) and the
  route's own. The `401`, `403` and `429` of the credential and the request
  limit, and the limiter's `400` for an `X-AH-Device-Id` that is not a
  device id, come from the authentication, tenant and rate-limit middleware
  and keep the body of the layer that answers. The authentication and
  rate-limit layers answer with a problem document (`ProblemDetails`,
  `crates/ah-rest-server/src/error.rs`): no credential, a session, UI or SDK
  token, an `ApiKey` or `Bearer` on a hub without REST authentication, and
  the `429`. The tenant middleware answers a credential it validates and
  refuses, such as an API key that does not authenticate or an enrollment
  token that does not validate or lacks the scope, with its own
  `{"error": "unauthorized" | "forbidden", "message"}`, as on every route.
  _Decided (session-search-mgr, 2026-12-08)._

  | Status | Codes                                                                                                            |
  | ------ | ---------------------------------------------------------------------------------------------------------------- |
  | `400`  | `not-a-bundle`, `unsupported-version`, `truncated`, `malformed`, `bad-entry`                                     |
  | `401`  | no credential, one that does not authenticate, or an `ApiKey` or `Bearer` on a hub without REST authentication   |
  | `403`  | `wrong-recipient`, `unknown-source`, `bad-signature`, `key-unwrap-failed`; a credential the route does not admit |
  | `413`  | `too-large`                                                                                                      |
  | `415`  | `unsupported-media-type`                                                                                         |
  | `429`  | the request limit, with `Retry-After`                                                                            |
  | `500`  | `write-failed` (adds `sessionId` and `writtenBeforeFailure`); `store-error`, a store that fails                  |
  | `501`  | `not-served` (a multi-tenant server)                                                                             |
  | `503`  | `vault-locked`, `no-vault`; `history-key-missing`, `index-opening` (a SQLite hub, above)                         |

### How a device obtains the import token

_Approved 2026-12-08 by session-search-mgr (design)._

Serves: HSS-AREQ3, HSS-AREQ4. It completes Decision 2 for a device that has
no API key for its hub: the enrollment's token with the
`chat_history_import` scope. It mirrors the issuance of the
`session_import` scope
([Fleet-Session-Archive.md §3](Fleet-Session-Archive.md#3-import-flow),
"Authentication"; [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md)), and
differs from it only where a chat import differs: it unlocks the hub's
vault, and a multi-tenant server does not serve it.

- **The control message.** The executor asks for the token with a new
  control message, `IssueChatHistoryImportToken` (no fields), on its
  SVID-authenticated fleet connection. The gateway answers with the
  existing `RecordingUploadTokenIssued` or `RecordingUploadTokenRefused`.
- **What the gateway signs.** A recording-upload token
  (`RecordingUploadClaims`, signed by the same key) with the scope
  `chat_history_import`. The gateway takes the executor id and organization
  from the SVID, as for `session_import`. The token names no session, and
  it has the lifetime of a recording-upload token (at most an hour). The
  gateway refuses it on a multi-tenant server (recognised as for
  `session_import`, `authoritative_executor_tenant`: a PostgreSQL store,
  except the single-owner PostgreSQL hub's own database, whose hub is
  single-user and serves the route; the gateway tells them apart by
  `Database::is_single_owner_postgres`), since the route answers `501`
  there. It refuses it to a per-session VM's session-scoped identity too,
  as it refuses that identity a `session_import` token: the VM serves one
  agent session, and an agent session must not write the owner's chat
  history. Amended in HSS6 step 2: the single-owner exception and the
  per-session VM. _Decided (session-search-mgr, 2026-12-09)._
- **Where it is accepted.** The tenant middleware accepts the scope only on
  `POST /api/v1/chat-history/import`, and only on a single-user server;
  every other route refuses it, and the recording handlers refuse it on
  their routes. The tenant context is tenant zero, and the chats belong to
  the store's one member (on PostgreSQL the owner principal
  `single-user`), whatever owner the SVID names: a single-owner hub has one
  owner.
- **Why a scope of its own.** A `session_import` token admits the session
  import and recording routes; a chat import unlocks the hub's vault. Each
  credential admits the least it needs, so neither scope admits the other's
  routes.
- **The control socket.** `ah chat-history sync` and the creation-time send
  of `ah ask` run as the user, not inside the enrollment daemon that holds
  the fleet connection, so they ask the daemon over its owner-only control
  socket (mode 0600):
  - a new `ControlRequest` variant, `ChatImportToken`, on the wire
    `{"verb": "chat-import-token", "name": <optional>}` (an explicit serde
    rename), where `name` is the enrollment, the default one when absent;
  - answered by a new `ControlResponse` variant, `ChatImportToken`, on the
    wire with `kind` `chat-import-token` and the fields `enrollment`,
    `remote_server`, `token` and `expires_in_secs`, or by `Error` when there
    is no such enrollment, it is not connected, or the server refused. The
    daemon asks over the enrollment's live connection, trying a transport
    failure three times; a refusal is final. The token is never printed
    (its `Debug` is redacted);
  - the client asks again when the hub refuses an expired token, once per
    request.
- **Which credential the client presents.** As `ah session import --upload`
  resolves it: the server's configured credential when it has one (the
  session `ah login` stored for it, else its `[servers.<name>]` API key);
  otherwise this token, from the enrollment whose `remote_server` is the
  hub's URL. With no hub named, the hub is the default enrollment's, with
  its token.
- **The uploader is recorded.** The route records who uploaded each bundle,
  so a bad bundle can be traced to its device: for this token, the
  executor id it carries (the value the gateway took from the SVID); for a
  configured API key or login session, that credential's own principal.
  The uploader is in the route's log line, of an import and of a refused
  bundle alike, and in the `200` body (`uploader`, "The ingestion route",
  "Response `200`"). The route imports nothing it cannot attribute: a
  request whose credential does not resolve to an uploader is answered
  `401`, which no credential the layers before the handler admit can
  reach. Amended in HSS6 step 2: the refusal's log line, since a bad bundle
  is refused, and the `401`. _Decided (session-search-mgr, 2026-12-09)._
- **Milestone.** HSS6 step 1 built the scope, its minting
  (`RecordingUploadTokens`) and its acceptance; its tests mint tokens
  directly. The control message, the gateway's answer and the control-socket
  request are built before `ah chat-history sync` (HSS6 step 2), and tested
  over a real hub and an enrolled executor; step 2 also records the
  uploader and tests it for each kind of credential.

### Browser-automation chats are indexed when they are created

_Approved 2026-12-08 by session-search-mgr (design; fsa-mgr may object)._

Serves: HSS-AREQ4.

- **Which paths create a provider chat.** Every chat Agent Harbor creates at
  a chat service goes through one function: `query_chat_service`
  (`crates/ah-cli/src/cloud_coding.rs:3501`), which drives the Electron
  automation host's `submitResearchBrief`
  ([Browser-Automation/README.md → "The `submitResearchBrief` result"](Browser-Automation/README.md#the-submitresearchbrief-result)).
  Its one caller is `query_parallel`
  (`crates/ah-cli/src/parallel_query.rs:183`), called by `ah ask`
  (`crates/ah-cli/src/ask.rs:484`; `ah research`'s legacy mode delegates to
  it, `crates/ah-cli/src/research_cmd.rs:702`), by `POST /api/v1/ask`
  (`crates/ah-cli/src/ask_engine.rs:303`, served by `ask`,
  `crates/ah-rest-server/src/handlers/sdk.rs:3242`) and by `ah spec`'s review
  (`crates/ah-cli/src/spec.rs:2257`). The recording step below sits in that
  path, after a chat-service query returns, so it covers each caller in the
  process that ran the query (the CLI, or the daemon for `/ask`). The other
  Electron uses read and create no chat: the backfill host, `ah threads`,
  login checks.
- **Chats an agent drives through `ah browser` are not these** (Decision 7).
  An `ah browser` instance (`crates/ah-cli/src/browser_host.rs`) runs an
  agent's scripts on any page, and Agent Harbor does not know that a page is
  a chat or which conversation it created. Such a chat is in the account's
  history, and reaches the hub by backfill and sync, with source `chat`.
- **The record.** A query that returns an answer and a provider conversation
  id is written to the device's chat-session store as the chat of
  `(provider, account_key, provider_conversation_id)`, with the session id
  `<provider>:<account_key>:<id>` (Chat-History-Sync-State.md §6.4) and the
  origin `agent_ask`, its `in_agent_shell`, `incognito` and
  `ahr_session_id` set
  ([Encrypted-Chat-History-Database.md §5.2](Encrypted-Chat-History-Database.md#52-coupling-with-in_agent_shell---private-and-ahr-recordings),
  item 2). Its payload is the question and the answer as turns, appended to
  the turns already stored for that conversation when the ask continued one
  (`--session`, `--continue-session`). It has no source capture, so a later
  backfill of the same conversation, which has one, replaces its body and
  keeps its origin (import rule 4; `kept_identity`,
  `crates/ah-local-db/src/chat_history.rs:3601`).
- **Temporary chats are not indexed as chats** (Decision 3). A `--private`
  ask (the default inside an agent shell, Encrypted-Chat-History-Database.md
  §5.2) opens a temporary chat, which has no provider conversation id and so
  no key to deduplicate by. It is not recorded as a chat and not sent. Inside
  a recorded session the consultation is part of that session's recording,
  which is indexed (HSS-AREQ2); outside one, the person asked for privacy.
- **The account.** The key needs the provider's account id. The automation
  host establishes it for `submitResearchBrief` by the provider's rule of
  [Chat-History-Sync-State.md §4.1.2](Chat-History-Sync-State.md#412-account-ids-per-provider)
  and returns `providerAccountId` and `accountEmail` with the answer, as it
  does for the backfill's reads (§4.1.1). With no valid id the chat is not
  recorded: there is no profile or email fallback (§4.1). The ask still
  succeeds; it says `not indexed: account-id-unavailable` on stderr and in
  its JSON (`indexed: false`, `reason`).
- **To the hub at once.** Right after the local write, the same process
  sends the chat to its hub (resolved as the sync resolves it) as a bundle
  through the ingestion route, sealed to the vault, and records the
  acknowledgement as the sync does. No sync step is needed. The send is
  bounded (10 seconds) and never fails the ask; a failure is reported like a
  missing account id (`reason: hub-unreachable` or the route's code), and the
  chat stays unacknowledged. A device with no hub keeps the chat in its own
  store, which is its index. An ask run on the hub itself sends a chat the
  hub already holds, which the route answers `unchanged`.
- **Retry** (Decision 4). The bundle a creation-time send posts carries,
  beside the chat just created, every `agent_ask` chat of the device that
  the hub has not acknowledged since its last local write, at most 100,
  oldest write first. So browser chats whose send failed catch up on the next ask, and
  the next `ah chat-history sync` sends whatever is left. Human chats wait
  for a sync (HSS-AREQ3: on demand).
- **Bundle entries of origin `agent_ask`.** Such an entry carries
  `ahrSessionId` and never `ahrPath`, a path on the device that recorded it.
  The bundle's entry rules accept it (the import's step 6,
  Encrypted-Chat-History-Database.md, "Moving history between devices");
  export selects human chats only.

### The `source:` key on the hub

_Approved 2026-12-08 by session-search-mgr (design; fsa-mgr may object). The
stored source of a coding session is a schema change of
Encrypted-Chat-History-Database.md, which SDS30 owns._

Serves: HSS-AREQ7 (the catalogue's `source` key, "The key catalogue").

- **Each item's source.** It is derived from what the item already is, never
  from a label a client sends:

  | Source     | Items                                                                                                           | Read from                                                                  |
  | ---------- | --------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------- |
  | `native`   | A coding session recorded by Agent Harbor (no `imported_sessions` row)                                          | `coding_source` of the session index entry                                 |
  | `imported` | A coding session with an `imported_sessions` row (Fleet-Session-Archive.md §3); a native session found in place | The same; an `agent_native` hit is always `imported`                       |
  | `chat`     | A chat of `origin_kind = human` (backfilled, imported or synced)                                                | `chat_sessions.origin_kind`, or the `conversations` record's `origin_kind` |
  | `browser`  | A chat of `origin_kind = agent_ask` (the record above)                                                          | The same                                                                   |

  The WebUI's source badge ("The hits") uses the same rule.

- **A coding session's stored source** (Decision 5). The session index
  writes `native` or `imported` into its entry's `coding_source` column when
  it builds the entry, from whether the session has an `imported_sessions`
  row. The column, its values and how existing entries get theirs are in
  [Encrypted-Chat-History-Database.md → "A coding session's source on its index entry (HSS6)"](Encrypted-Chat-History-Database.md#a-coding-sessions-source-on-its-index-entry-hss6).
- **The search covers chats.** `GET /api/v1/search/sessions` searches the
  caller's chats too, through the chat-session seam's search
  (`ChatSessionStore::search`, the member's own chats only, FSA12), beside
  the session index. A chat hit is a hit of kind `chat` in the schema of
  [Federated-Session-Search.md §5](Federated-Session-Search.md#5-hit-classification--data-schema):
  `session_id`, `provider`, `account` (the label), `title`, `created_at`,
  `updated_at`, `matched_snippet`, `score`, `tier` (`authored`: a chat's
  text is all authored, SDS-AREQ17), `phrase`, and `source`. Every hit, of
  every kind, carries `source`.
- **The order of chat hits among coding hits** (Decision 6). The two
  sources' hits are merged by the cross-source rule of
  Federated-Session-Search.md §5, "Ordering across sources": by tier, then a
  phrase before words, then the most recently updated. Each source keeps
  SDS30's order within itself, and the merged order is the same on SQLite
  and PostgreSQL. A hit's `score` orders hits of its own source only.
- **Filtering.** `source` filters before ranking: on chats it is the
  plaintext `origin_kind` filter the seam already applies before any record
  is read (`ChatOriginFilter`, "One ranking for chat-history and
  coding-session search", "Filters first"); on coding sessions it narrows the
  session index's candidates by `coding_source`, before the candidate cap,
  on both backends. A query whose sources leave out one store does not
  search it. The route takes `source` and `not_source`, comma lists of the
  four values (the chat-history route's `not_` form,
  Encrypted-Chat-History-Database.md §7.1), and the hub's parse of a
  `source:` or `-source:` term of `q` means the same. Another value is `400`
  with the language's `invalid_value` error ("Errors").
- **Who sees chat hits.** Chat hits are reads of the `llm-chat-history`
  source: the principal must be admitted to it as for
  `GET /api/v1/chat-history/sessions`, and they are charged, masked and
  audited as those reads are. A principal that is not gets no chat hit, and
  a query that names `source:chat` or `source:browser` is refused `403`
  naming the source.
- **The CLI.** `source` is one of the filter keys the hub serves
  (`HubCapabilities`, `SEARCH_ENDPOINT` in
  `crates/ah-cli/src/session_search_query.rs`), with its alternatives and
  its negation; the rest of "The CLI (HSS3)" applies as it stands.

### Tests

_Approved 2026-12-08 by session-search-mgr (design; fsa-mgr may object)._

Each runs the real `ah` binary against a real hub, on SQLite and on a
single-owner PostgreSQL hub, with real test vaults and stores. The only
stand-in is the Electron automation host's chat service, replaced by the
fake host the `ah ask` tests already use: a test cannot sign in to a real
chat service.

- `chat_sync_idempotence` (the plan's "chat sync idempotence"): two syncs
  of the same store leave one hub entry per chat; the second sends nothing;
  `--all` sends everything and the hub answers `unchanged` for each and
  changes no row; a chat sent from two devices of the vault is one entry.
- `chat_sync_batches_resume_after_a_failed_batch`: a batch that fails leaves
  the earlier ones acknowledged, and the next run sends only the rest. The
  failure is the hub's request limit: `rate-limited`, with the hub's
  `Retry-After` reported.
- `chat_import_route_refuses_another_vaults_bundle`: `wrong-recipient` and
  `unknown-source`, with nothing written and the vault not unlocked; and
  `vault-locked` for a bundle of the hub's vault while that vault is locked,
  with nothing written.
- `chat_import_route_refuses_a_session_capability_token`: a session
  capability token is refused `403` and nothing is written; the API key and
  a token with the `chat_history_import` scope are admitted.
- `chat_import_route_refuses_a_rest_credential_without_rest_auth` (SQLite
  only): a hub without REST authentication answers `401` to an `ApiKey`, a
  `Bearer` and no credential, although it has a vault. These `401`s, the
  credential refusals of the test above and the request limit's `429`
  (`chat_import_route_limits_requests_per_credential`) carry their layer's
  body (above, "Errors"), never the route's `{"error": {"code"}}`.
- `chat_import_route_is_scoped_to_the_tenant_and_member`: the rows land
  under tenant zero's member on SQLite and under `single-user` on the
  single-owner PostgreSQL hub; a multi-tenant server answers `501` before it
  reads the body.
- `chat_import_route_refuses_another_media_type`: no `Content-Type`, or any
  media type but `application/vnd.agent-harbor.ahh`, is `415`
  `unsupported-media-type` before the body is read, with nothing written;
  the media type in another case and with a parameter is accepted.
- `chat_import_route_accepts_a_bundle_over_two_mib`: a valid bundle larger
  than the HTTP framework's default 2 MiB body limit is imported.
- `chat_import_route_answers_503_while_the_index_opens` and
  `chat_import_route_answers_503_without_the_history_key` (SQLite only):
  `503` `index-opening` while the history index's open is held, then the
  same bundle imported once it finishes; `503` `history-key-missing` with
  no history master key. `chat_import_route_keeps_500_for_a_store_failure`:
  a store that fails is `500` `store-error`, on both backends.
- `browser_chat_is_searchable_without_sync` (the plan's second clause): an
  `ah ask` through the fake host is found on the hub by `source:browser`
  and a phrase of its answer, with no sync run; a continued ask appends its
  turns to the same entry.
- `browser_chat_without_account_id_is_not_indexed`: the ask succeeds and
  reports `account-id-unavailable`; nothing is written locally or on the
  hub.
- `private_ask_is_not_indexed_as_a_chat`: a `--private` ask writes no chat
  locally and sends nothing to the hub.
- `browser_chat_send_failure_is_retried_by_the_next_ask`: with the hub
  unreachable, an ask reports `hub-unreachable`; the next ask's send carries
  both chats, and both are found on the hub.
- `browser_chat_survives_a_later_backfill`: a backfilled copy with a source
  capture replaces the body, keeps `agent_ask`, and stays one entry.
- `source_filter_operator_matrix`: a hub seeded with one item of each source
  returns exactly the matching items for each `source:` value, its negation
  and alternatives, through the route's parameters and through `q`; chat
  hits are ordered among coding hits by tier, then phrase, then recency, on
  both backends.

### Decisions

The design choices are session-search-mgr's (2026-12-08; fsa-mgr may object).
Each is in the body where it applies.

1. **The device pushes.** It seals the bundles and posts them to the
   ingestion route; the hub needs no route to devices, which sit behind NAT
   and sleep ("`ah chat-history sync`"). _Decided (session-search-mgr,
   2026-12-08; fsa-mgr may object)._
2. **The credential** is the one `ah session import --upload` presents, with
   the `chat_history_import` scope on an enrollment token; a session
   capability token is refused ("The ingestion route"). _Decided
   (session-search-mgr, 2026-12-08; fsa-mgr may object)._
3. **`--private` chats are not indexed as chats** ("Browser-automation chats
   are indexed when they are created"). _Decided (session-search-mgr,
   2026-12-08; fsa-mgr may object)._
4. **Retry** is the next sync, and the next creation-time send carries up to
   100 unacknowledged browser chats (the same section). _Decided
   (session-search-mgr, 2026-12-08; fsa-mgr may object)._
5. **A coding session's source is a stored column on its index entry**
   (`coding_source`; "The `source:` key on the hub", and
   Encrypted-Chat-History-Database.md). _Decided (session-search-mgr,
   2026-12-08; fsa-mgr may object)._
6. **Chat hits are ordered among coding hits by the cross-source rule** of
   Federated-Session-Search.md §5: tier, then phrase, then recency (the same
   section). _Decided (session-search-mgr, 2026-12-08; fsa-mgr may
   object)._
7. **Chats an agent creates by driving a chat site through `ah browser` are
   out of scope**; they arrive through backfill and sync, with source `chat`
   ("Browser-automation chats are indexed when they are created"). _Decided
   (session-search-mgr, 2026-12-08; fsa-mgr may object)._

The hub's custody of the vault keys is the operator's decision, HSS-AREQ10.
