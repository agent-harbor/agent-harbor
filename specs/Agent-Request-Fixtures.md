---
title: Agent Request Fixtures (Tool-Definition Tracking)
status: Draft
last_updated: 2026-07-19
---

# Agent Request Fixtures (Tool-Definition Tracking)

## Summary

Agent Harbor keeps **git-tracked example requests** captured from third-party agents so we can
see how each agent's **tool definitions** (the `tools`/`functions` array, including the
question/ask tool this campaign cares about) evolve across agent versions. These fixtures are
the research vehicle for designing agent-agnostic features like the
[`agentQuestion`](Agent-Question-Automation.md) event.

In practice the infrastructure has been underdeveloped and noisy: fixtures live in **several
scattered directories**, and the "should we re-record this example?" check **refreshes the
file on almost every run** even when the tool definitions did not change — leaving developers
(and agents) unsure whether the churn is meaningful or should be committed. This spec defines
what the fixtures are _for_, fixes the refresh-detection so a fixture changes **iff the tool
definitions materially change**, and consolidates the storage.

## Goals

- State the single purpose: a fixture records a third-party agent's **tool definitions** for a
  given version, and is re-recorded **only** when those definitions materially change.
- Make the captured artifact and the staleness comparison a function of the **tool definitions
  only** — not the volatile request envelope (system prompt, sampling params, message history,
  ordering).
- Consolidate the scattered `agent-requests/` directories into one canonical location with a
  single capture command and clear commit guidance.

## Non-Goals

- The runtime AHR LLM-request capture pipeline (token usage, event fusion) — that is a
  different path ([`LLM-Request-Capture.md`](LLM-Request-Capture.md),
  [`AHR-Event-Fusion.md`](AHR-Event-Fusion.md)); these fixtures are a dev-time tool-definition
  record produced by the scenario mock backend, not by the AHR pipeline.
- The scenario format itself — see [`Scenario-Format.md`](Scenario-Format.md).

## Current Reality (what exists, and the flaw)

- **Scattered fixtures.** Captured requests live under multiple `agent-requests/` roots —
  e.g. `crates/llm-api-proxy/agent-requests/{agent}/{version}/request.json`,
  `crates/ah-tui/agent-requests/claude-code/*/request.json`, a top-level
  `agent-requests/codex/*/request.json`, and
  `tests/e2e-tests/acp-client-runs-scenario/agent-requests/codex/*/request.json`. This is the
  "various directories" churn developers see.
- **Capture/refresh path.** `save_agent_request` in
  `crates/llm-api-proxy/src/scenario/mod.rs` (≈`:932-1023`) writes a fixture, driven by the
  scenario mock backend under `--strict-tools-validation` (with
  `FORCE_TOOLS_VALIDATION_FAILURE=1`); the base dir comes from
  `LLM_API_PROXY_AGENT_REQUESTS_DIR` (unset ⇒ repo). It writes only if the parsed existing
  file differs (`existing_value == stable_content` at ≈`:1006`).
- **The flaw.** The only normalization is a 4-field denylist
  `MASKED_REQUEST_FIELDS = [messages, metadata, max_tokens, stream]` (≈`:903-911`), removed
  shallowly from the top level. Crucially the **`system` prompt is not masked** — and it
  embeds highly dynamic context (current date, cwd, git status, environment), so the saved
  fixture differs on essentially every capture even when the `tools` array is byte-identical.
  There is also **no key/array-order canonicalization**, and other volatile fields
  (`temperature`, `top_p`, `tool_choice`, `thinking`, `anthropic_beta`, `cache_control`, …)
  pass through. Net: the fixture is rewritten constantly, producing meaningless diffs.
- **The building blocks for the fix already exist.** `DeclaredTools::from_request_payload`
  and `tool_entry_name` (`crates/llm-api-proxy/src/scenario/tool_profiles.rs` ≈`:2409`,
  `:2421`) extract just the tool entries (handling both Anthropic/Responses `name` and
  chat-completions `function.name` shapes); `canonical_capability_name` (≈`:2504`) collapses
  alias renames. `save_agent_request` simply does not use them today.

## Design

### A fixture is the canonicalized tool definitions

The fixture content — and the staleness comparison — is the **canonicalized set of tool
definitions**, nothing else:

1. **Extract** only the tool definitions from the captured request (reuse
   `DeclaredTools`/`tool_entry_name`), keeping each tool's full schema (name + description +
   `input_schema`/parameters), discarding the request envelope (`system`, `messages`,
   sampling params, beta/cache flags, metadata, stream).
2. **Canonicalize** deterministically: sort the tools by canonical tool name
   (`canonical_capability_name`, so alias renames don't reorder), recursively sort object
   keys, and strip per-tool volatile decorations (`cache_control` markers). Serialize the
   canonical form pretty-printed.
3. **Compare & write only on a material change**: diff the canonicalized tool definitions
   against the recorded fixture; rewrite **iff** they differ. Because `system`, sampling
   params, ordering, and caching are gone, the fixture changes **only** when a tool's name,
   description, or schema actually changes — exactly the intended semantics.

This makes every committed diff meaningful: a changed fixture _is_ a changed third-party tool
definition, which is precisely the signal this campaign (and `agentQuestion` design) wants to
watch.

### Consolidated storage & capture

- **One canonical root** for fixtures (single `agent-requests/` location), keyed by
  `{agent}/{version}/tools.json` (the file is the canonical tool-definition set, so name it
  for what it is). Migrate the scattered copies into it; tests that must write to a scratch
  location keep using `LLM_API_PROXY_AGENT_REQUESTS_DIR` pointed at a temp dir.
- **One capture command** (a `just` target) that runs the scenario mock backend in capture
  mode against a recorded/scripted exchange and updates the canonical fixtures. Capturing from
  live agents stays a manual, opt-in step (no provider calls in CI).

### Single request-capture mechanism

Every request the proxy observes — whatever wire protocol carried it — flows through **one**
capture mechanism in `crates/llm-api-proxy/src/request_recorder.rs`:

- **`CapturedRequest`** `{ agent, version, wire, tools, full_body, timestamp, request_id, extra }`
  is the single record shape, and **`RequestRecorder::record`** is the ONE writer of the
  consolidated request-dump sink (JSONL). It replaces the two hand-rolled
  `{"type":"request","body":…}` writers that used to live in
  `ScenarioPlayer::log_request` and the amp backend's `mirror_tools_to_request_log`.
- **Each wire adapter fills only `tools`** — the sole legitimate per-protocol difference. The
  chat adapter (`log_request`) parses them from the HTTP body (`declared_tool_definitions`,
  handling the Codex WebSocket warmup's nested `input[].tools`); the amp backend fires a
  `ToolsRegisterHook` with its `executor_tools_register` array and the proxy records it
  (`wire = amp`); cursor carries its schema client-side, so it records an empty set and stays
  corpus-exempt as **data** (via the coverage gate's documented allowlist), not via special
  cases scattered across scripts.
- **Both capture stacks converge on this one recorder.** The scenario-mock backend (chat + amp)
  and the REAL/transparent raw-TLS-MITM path (`crates/llm-api-proxy/src/mitm.rs`) now feed the
  SAME `RequestRecorder`, so the transparent path refreshes the change-point corpus identically —
  there is no second capture stack. A shared `tee_request_record` helper, called from both the
  HTTP/1.1 and HTTP/2 handlers where the shielded body is in scope (and gated on the same
  `inference_endpoint` classification as the semantic-event path), parses the body once, extracts
  tools via the shared `declared_tool_definitions`, picks `wire = cursor` for cursor hosts (whose
  Connect/protobuf body yields empty tools and stays corpus-exempt as data) or `wire = chat`
  otherwise, and records a `CapturedRequest`. The tee records the **shielded** body (secret
  placeholders in place of real values — the correct security posture; tool schemas are not
  secrets). Because `agent`/`version` cannot be inferred from the wire, the launcher supplies them
  via `raw-tls-mitm-launch --agent/--agent-version/--request-log`; absent `--agent` the tee is a
  no-op and existing callers are unaffected. A live session's log carries the request bodies only
  when fixtures are asked for ([LLM-Request-Capture.md](LLM-Request-Capture.md) LRC-AREQ8): set
  `llm-proxy.request-fixtures = true` in the user configuration, or `AH_REQUEST_FIXTURES=1` for one
  launch, and the launcher passes `--request-fixtures`. Otherwise each line is the request's
  metadata record (wire, tool count, the body's length and SHA-256), which `from-log` cannot
  refresh the corpus from. The recorder shares an internal write-lock across
  clones so the HTTP/2 stream tasks (one per stream) append records concurrently without
  interleaving.
- **One corpus-refresh tool** — the `capture-agent-request-fixtures` binary — is the single
  Rust entry point behind both `just capture-agent-request-fixtures` and
  `just record-agent-archive`. It absorbs what used to be split across a standalone recorder
  crate, `scripts/extract-agent-request.py` (now a `from-log` subcommand: the recorder records
  which record carries tools, so no body re-scan), and the `canon_tools()` change-point walk in
  `scripts/capture-agent-archives.sh` (now a `change-point` subcommand using the one Rust
  canonicalization function). `scripts/capture-agent-archives.sh` is reduced to pure orchestration.
- **One canonicalization function** — `llm_api_proxy::scenario::canonical_tool_definitions` — is the only
  place tool definitions are canonicalized. The coverage gate no longer re-canonicalizes with
  its own key-sort: because every committed `tools.json` is already Rust-canonical, it compares
  the files byte-wise (and a `capture-agent-request-fixtures canonicalize <file>` subcommand
  exposes the Rust canonical form for out-of-band use).
- **Commit guidance, stated in the fixture dir's README**: commit a fixture change **only**
  when it represents a real tool-definition change for that agent version; the material-change
  detection guarantees no other diff is produced, so an unexpected diff is itself a signal
  (either a genuine tool change to record, or a bug in canonicalization to fix — never
  "ignore the churn").

### Change-point corpus model (rolling window)

For the rolling multi-version compatibility window (`nix/agent-versions.nix`), the
canonical `agent-requests/<agent>/<version>/tools.json` corpus is a **change-point
corpus**, not one-archive-per-version. An archive is committed **only at the
versions where an agent's canonical tool schema first CHANGES**, keyed by the
version where the new schema appears. This follows directly from the
material-change semantics above: consecutive versions with byte-identical
canonical tool definitions collapse to a single archive.

- **Resolution.** A version WITHOUT its own archive resolves to the change-point
  archive at the **latest archived version `<=` it** — the schema in effect at
  that version. The record-arm resolver `agent_archive_dir_for`
  (`tests/e2e-tests/acp-client-runs-scenario/tests/session_file_ahr_agreement.rs`)
  implements this against the chronological Nix window order. Example: with
  claude-code change points at 2.1.142 and 2.1.152, version 2.1.150 resolves to
  the 2.1.142 archive.
- **Capture-on-change.** `scripts/capture-agent-archives.sh` orchestrates a run
  per version (in `nix/agent-versions.nix` **list order** — authoritative and
  chronological, NOT a naive semver sort; amp's `0.0.<epoch>-g<sha>` and grok's
  calendar/opaque tags break naive semver ordering) and hands each run's
  consolidated request log to the `capture-agent-request-fixtures` binary. A
  single Rust `change-point` pass then keeps an archive for a version only when
  its canonical `tools.json` differs from the previous kept version's, pruning
  the redundant corpus + archive dirs. The dedup uses the one Rust canonicalization function
  (there is no bash `canon_tools()`).
- **Observation record.** A version that resolves to an older archive is
  _unchanged_ only if it was observed. Every capture run therefore records, per
  version it ran, in the committed `agent-requests/<agent>/observations.json`:
  the version, the digest of the agent binary, the adapter and wire it ran
  through, the outcome (`captured`, or the failure), and the digest of the
  canonical `tools.json` it produced. A version whose latest record is not
  `captured` is _unknown_, never _unchanged_, whatever archive it resolves to.
- **Coverage gate.** `scripts/check-agent-archive-coverage.py` enforces four
  change-point invariants over the Nix window order plus the committed archives:
  (a) **resolvability** — every in-window version resolves to some archived
  version `<=` it (so the earliest in-window version must have its own baseline
  archive); (b) **no redundancy** — no two consecutive committed in-window
  archives have identical canonical `tools.json`; (c) **no junk** — every
  directory under `agent-requests/<agent>/` is a real in-window version or an
  entry on a documented allowlist. The allowlist carries intentional NON-WINDOW
  capability-evidence fixtures (e.g. the `-acp` adapter captures, OpenCode's
  `question`-tool history, and the `gemini-cli/0.40.1` survey fixture) consumed
  by the version-aware question-capability registry tests; and (d) **observed** —
  every in-window version has a `captured` observation record whose `tools.json`
  digest equals that of the archive it resolves to. `cursor` stays exempt from
  (a), (b) and (d) (client-side tool schema; no wire-logged `tools` request).

## Relationship to Agent Question Automation

These fixtures are how we keep the [`agentQuestion`](Agent-Question-Automation.md) per-agent
mapping honest: the question tools (Claude `AskUserQuestion`, Codex `request_user_input`,
Gemini `ask_user`, Cline `ask_followup_question`, …) appear in the captured tool definitions,
so a change to any of their schemas surfaces as a fixture diff and prompts us to revisit the
`agentQuestion` translation/capability table. Capturing and tracking these question tools is a
deliverable of the Agent-Question-Automation initiative, built on the fixed infrastructure
here.

## Cross-References

- [`Agent-Question-Automation.md`](Agent-Question-Automation.md) — consumes these fixtures to
  track agents' question tools.
- [`Scenario-Format.md`](Scenario-Format.md) — the scenario mock backend that produces fixtures.
- [`LLM-Request-Capture.md`](LLM-Request-Capture.md), [`AHR-Event-Fusion.md`](AHR-Event-Fusion.md)
  — the distinct runtime capture pipeline (not the fixture source).
