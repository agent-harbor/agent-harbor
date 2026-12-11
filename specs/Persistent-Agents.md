---
status: Draft
last_updated: 2026-10-12
---

# Persistent Agents

<!-- cspell:words fixpoint -->

> **Status:** ☐ Proposed. Instances: the [Spec Index agent](Spec-Index-Agent.md), the
> [fleet manager](Manager-Agent.md#the-fleet-manager), and
> [ad-hoc oracles](#ad-hoc-instances). The [Coordinator](Coordinator-Agent.md) was
> specified as the first accumulating instance and is superseded by the fleet manager.

## Summary

A **persistent agent** is a long-lived agent session whose accumulated context is
its product. Other agents and people consult it by asking it questions; it answers
from what it already holds instead of rediscovering it. Each instance differs in
what it holds and how that is kept current; everything else — identity, lifecycle,
how questions are answered, what it costs, how that cost is bounded — is common
and specified here.

An instance is declared by an Extension's `[[persistent_agents]]` part
([Extensions](Extensions.md#persistent_agents)), usually shipped as an
[enabled practice](Enabled-Practices.md), and maintained by the server
(see [Lifecycle](#lifecycle)). Two kinds of instance are not declared by a part: the
fleet manager, which the server maintains under `[fleet_manager]`, and
[ad-hoc instances](#ad-hoc-instances), which a fleet manager starts and retires.

## Two Ways to Hold Context

| Kind                    | Context is                                                                            | Kept current by                                                                   | Bounded by                                                                             | Instance                                                                                                                       |
| ----------------------- | ------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| **Three-Group Rolling** | three external file groups (Workspace Index, Manager Behavior Files, Manager Journal) | a new session spawned per event, seeded in a fixed append-only order (2026-11-13) | **zero-compaction rolling restart** shifting the seed's journal baseline (`FM-AREQ24`) | [Fleet & campaign managers](Manager-Agent.md#the-managers-three-part-context-live-monitor-deltas-and-zero-compaction-rollover) |
| **Accumulating**        | the history of a feed the agent consumed                                              | delivering new events as ordinary turns                                           | compaction at a token budget                                                           | Ad-hoc feed-consuming oracles                                                                                                  |
| **Materialized**        | a synthetic session that read one artifact, plus an edit log                          | appending synthetic edits of the artifact                                         | a size budget on the artifact and periodic rebuild                                     | Ad-hoc artifact oracles ([Spec Index](Spec-Index-Agent.md) when standalone)                                                    |

A **Three-Group Rolling** manager session combines the best of both worlds (`FM-AREQ22`..`FM-AREQ25`):
all durable state lives on disk in the workspace root repository (which follows the
`-pm` / `spec` always-latest branch model, `mainline = "latest"`) across the Workspace
Index (`workspace-index-path`, default `.ah/workspace-index.md`), Manager Behavior Files
(`AGENTS.md`, `.ah/manager/*.md`, `.ah/autonomy.md`), and timestamped Org-mode Manager
Journal files under the configurable `manager-journal-dir` (default `.ah/manager-journal`
at `<manager-journal-dir>/<YYYY>/<MM>/<YYYY-MM-DDTHH-MM-SSZ>-<slug>.org` plus
`<manager-journal-dir>/standing-state.org`). While running, `ah agent notifications`
delivers delta updates for all three file groups in-context; when `context-token-budget` is
reached, the server never runs lossy LLM `/compact` — it simply starts a fresh session loaded
with the latest Workspace Index, Manager Behavior Files, and the trimmed tail of the Manager
Journal, atomically moving the manager's handle.

An accumulating agent's knowledge exists only in its context, so losing context
loses knowledge. A materialized agent's knowledge is a file, so its session can be
discarded and rebuilt from that file at any time; the session exists only to make
asking cheap.

## Session Identity: Handles and Descriptions

A persistent agent is addressed by its **handle**, written short, rather than by
its session ID: `@coordinator`, `@spec-index`. The handle is the session's name,
unique among the live sessions of its scope
([Session-Handles.md](Session-Handles.md)). The part declares it, and it resolves
wherever `ah session` accepts a `SESSION_ID` (SH-AREQ7). An earlier draft called
this an alias; the `agent-upgrades` manager's 2026-11-06 decision D1 under R32
made the alias and the handle one concept ("--name replaces the planned --alias,
including Persistent-Agents.md"). When the server replaces the session behind a
handle (a materialized rebuild, or a reset), it moves the handle to the
replacement atomically (SH-AREQ5), so callers never track session IDs. Every move
is recorded.
The part also declares a one-line **description** ("Workspace overview and
interventions", "Which specs matter for a task"), shown by `ah session list`
beside the handle. Any session may be given a name and a description at start;
persistent agents are simply the sessions that always have them.

## Questions

A question is an ordinary `ah session prompt` to the agent's handle. What happens to
it depends on the session's **prompt mode**, fixed when the session starts:

- `turn` (the default for ordinary sessions): the prompt is a normal turn and
  becomes part of the session's history.
- `fork` (the default for persistent agents): the prompt is answered by a
  **short-lived fork** of the session at its latest state. The fork's answer is
  returned to the asker, the fork ends, and nothing is written to the parent.

`ah session prompt --btw` forces a fork for one prompt to any session, whatever its
mode; `--inline` forces an ordinary turn on a fork-mode session, for an operator who
means to change what the agent holds. The server's own deliveries to an accumulating
agent — its feed events — are always ordinary turns.

A fork is the persistent agent's common tactic, not an edge case: the agent's
context is its product, so anything that would spend that context on one
question's digression happens in a fork instead. Forks are also how a session is
**seeded** from a persistent agent — a campaign manager can start as a fork of an
oracle that already knows its domain and begin informed (see
[Seeding a session](#seeding-a-session)).

### How a fork is made

A fork inherits the parent's context, and is cheap only if its first request
reproduces the parent's last request prefix byte-for-byte so that the provider's
prompt cache is read rather than rewritten. Per agent, in order of preference:

1. **A native fork**, either as a separate short-lived process — Claude Code
   `--resume <id> --fork-session`, Codex `codex exec fork --ephemeral <id>`
   (`codex fork` is the interactive picker) — or inside the parent's running
   agent, keyed by its ID: the Codex app-server's `thread/fork` with `ephemeral`,
   and ACP `session/fork` (goose, claude-code-acp, opencode). From Codex 0.155 only an
   ephemeral fork keeps the parent's cache key, and the app-server's
   `experimentalPredictionMode` (which requires a loaded, persisted parent and no
   configuration overrides) aims to keep its prefix too. On the pinned Codex
   0.154.0 neither exists, and an ephemeral fork is offered fewer tools than its
   parent, so no Codex fork is cache-eligible there; the ephemeral form is still
   chosen because it persists nothing
   ([Prompt Caching → Measured Fork Matrix](3rd-Party-Agents/Prompt-Caching.md#measured-fork-matrix)).
   goose's `session/fork` is an unstable ACP method that goose serves without
   advertising it in its capabilities, so an unadvertised `session/fork` is
   probed.
2. **Agent Harbor's session-file reconstruction**
   ([`session_forker.rs`](../crates/ah-core/src/session_forker.rs)), which writes a
   native session file ending at the fork point and launches the agent over it,
   without restoring a filesystem snapshot. It covers agents that keep one
   native session file per session ID — Claude Code, Gemini CLI and Qwen Code.
3. ☐ **A fork in TUI mode**
   ([Manager Agent, FM-AREQ33](Manager-Agent.md#fm-areq33-manager-forks-can-run-in-an-agents-terminal-ui)).
   Where the parent runs in its terminal UI, the fork runs in one too, so that
   the multiplexer shows the TUI behind each fork. It is a new TUI process
   started on the forked session, through the agent's own fork entry point: Claude
   Code `claude --resume <id> --fork-session`, Codex `codex fork <id>`, agy
   `ForkConversation` on its language server then `agy --conversation <new id>`.
   Typing a fork command into the parent's own TUI is not used, since it
   would change what the parent shows. Which of these reproduce the parent's
   prefix is measured as for the other mechanisms
   ([Manager Agent → How a Manager Session Is Made](Manager-Agent.md#how-a-manager-session-is-made-candidates-under-evaluation)).

When the parent's running agent cannot fork in place — an ACP agent that
neither advertises nor serves `session/fork` — the fallback depends on the agent
behind it, and is only ever a mechanism that can be carried out for that agent:

- **codex-acp** (0.13.0 answers `session/fork` with "Method not found") is
  forked with `codex exec fork --ephemeral`: its ACP session ID is the Codex
  thread ID, and the thread is persisted as a rollout in the `CODEX_HOME` the
  fork runs with. Codex is never reconstructed; its native fork reproduces its
  own rollout exactly.
- **Claude Code, Gemini CLI and Qwen Code** are reconstructed.
- **Any other agent has no fork mechanism**, and selection says so up front
  rather than starting a fork that is then refused. goose and opencode fork
  only through ACP `session/fork` (goose serves it unadvertised, opencode 1.14
  advertises it), and reconstruction would overwrite their single session
  database, so a goose or opencode parent run outside ACP cannot be forked.
  opencode's own `opencode run --session <id> --fork` persists the fork in that
  database and is not used.

The fork runs on the executor that hosts the parent, in the parent's working
directory and environment, under its own proxy session so its traffic and cost are
attributed to it. A seed (§ Seeding a session) is not made here and runs where it
is launched. Which mechanism actually preserves the prefix for each agent is
an empirical question settled by tests against real agent binaries, and recorded in
[Prompt Caching](3rd-Party-Agents/Prompt-Caching.md); the known prefix-breakers are
listed there.

☐ The Manager's per-event sessions use these mechanisms and others: a fresh
spawn from the journal, an agy language-server fork, and a running baseline
whose journal turns the proxy answers itself. They are candidates under
evaluation in [Manager Agent → How a Manager Session Is Made](Manager-Agent.md#how-a-manager-session-is-made-candidates-under-evaluation).

### Seeding a session

✓ `ah session new --seed-from <SESSION_ID>`
([CLI → Session aliases](CLI/session.md#planned-changes-session-names-descriptions-and-questions))
starts an ordinary, long-lived session whose history is the named session's
recording (its AHR) up to its latest completed turn, imported into the seeded
session's agent through that agent's `AhrImportCapability`
([Agent Session Supervision §7.3](Agent-Session-Supervision.md#73-target-execution-profile-and-capability))
— the same reader and production session writer for every agent, whether or not
it is the parent's. Process and in-process forks are not used: a process fork is
short-lived and runs in the parent's working directory and home, and an
in-process fork lives only as long as the parent's agent process. The rule that
Codex is never reconstructed applies to forks made for the parent's cache;
seeding does not carry the cache. The seeded session has its own role, prompt
mode, working directory and task, and its task arrives as its first prompt. Like
a question's fork, it writes nothing to the parent. Seeding carries knowledge, not
the parent's cache: a different role prompt or working directory is a
prefix-breaker, so the seeded session's first request is a cache write. A campaign
manager started this way from a domain oracle begins informed.

The mechanism above and the rules below were approved 2026-11-29 by the operator
(relayed by fm-mgr; FM2 Spec Changes records 6 to 9), replacing a fork "made by
the process or reconstruction mechanism above", which cannot give a long-lived
session with a working directory of its own for every agent. They are built
(FM2 slice S3, 2026-11-29; `crates/ah-cli/src/session_seed.rs`), except the
parts marked ☐ below.

**Another agent, and the context policy.** `--agent` may name an agent other than
the parent's. Every seed, same agent or not, runs the import preflight under the
default context policy before anything is written or launched: an agent that is
no continuation target, a `replay` result and a `structured_context` result the
policy does not admit are refused, naming the reason; a `native` import is
admitted and what its writer loses is reported. A seed into Gemini CLI, Qwen Code,
goose or opencode from a session of the same agent is exempt from the refusal of a
`structured_context` import while the target's context limit is undeclared; a
seed into them from another agent is still refused, and so is a lossy
`structured_context` result. That the exemption covers only the context-limit refusal, not the refusal of a
lossy `structured_context` result, is this text's reading of the ruling, confirmed
2026-11-29 by the operator (relayed by fm-mgr). Today a session can therefore be seeded into Claude
Code, Codex and Grok Build from any agent, and into Gemini CLI, Qwen Code, goose
and opencode from a session of the same agent.

**The cut, the task and the loss notice.** The latest completed turn is the AHR
prefix ending at the last agent message that follows the last user input with no
tool call still open; a later user input or open tool call (a turn in flight) is
left out, and a recording with no completed turn is refused
(`the session has no completed turn to seed from`). The cut's highest `event_idx`
is the seed's covered sequence. `--seed-from` needs a task (`PROMPT` or
`--prompt-file`); an empty start is refused. When the import is not lossless, the
launch prints to stderr
`note: seeded from <id> (<source agent> → <target agent>) is lossy: <losses>`, and
`--json` reports the import's coverage.

**Where it runs and what is recorded.** A seed is not a fork of § How a fork is
made, so that section's executor rule does not apply to it. The parent's
recording is read from the server that resolves the handle; the seeded session
runs where `ah session new` launches it, not necessarily on the parent's
executor, under its own proxy session. The seeded session's record names the
parent as `forkedFrom` (not `continuesFrom`), with the import's mode, agents,
covered sequence, capability revision and artifact digest. It inherits the
parent's repository history and, when permitted, its account
([Credentials Management](Credentials-Management.md) § Durable Persistence and
Lifecycle Preservation, item 1). Like `ah session resume --agent`, it is not yet a
step of the durable `SessionContinuationOperation`
([Agent Session Supervision §7.6](Agent-Session-Supervision.md#76-fork-with-any-supported-agentmodel));
Agent Session Supervision M8's `/branch` target-profile extension replaces this
path.

☐ Not built or not tested yet (FM2 slice S3, 2026-11-29): the
`disjoint-repository-llm-policy` refusal of a seed is not tested (the seeded row
starts with the parent's persisted account affinity, and the launch re-binds it
within its own repository policy as a continuation's launch does, but no test
seeds into a repository whose policy is disjoint from the parent's); and
a seeded launch with a server target (`--server`, `--api-base-url`)
or `--acp` is refused, because the seed is written and carried only by a launch
on this machine.

**A seeded parent's history exposure.** ✓ (FM2
Spec Changes record 20, approved 2026-12-04 by ZK; it replaces the REST read of record 17,
approved 2026-12-01). This is the reading of "It inherits the parent's repository
history".

A session's **history exposure** is the set of additional permissions it obtained
while it ran: access to sensitive data resources that are gated on accounts. A
repository whose code or history entered the session's context is one such
resource, and a governing data source is another; nothing in the rules below
treats repositories specially. The workspace metadata seeds the session's
**exposure record** at session start (the repositories the workspace includes,
whether the session's view is a subset of it, and the data sources that govern
them), and the record grows during the session through dynamic requests, such as a
granted access to a sensitive resource. The exposure set is also what decides which
accounts may continue the session when its account pin breaks during a credential
rotation ([Credentials Management](Credentials-Management.md) § Repository-Scoped
Provider and Account Routing & Restrictions, and § Session-to-Account Affinity and
Persistence).

The exposure travels with the session. The session's recording (its AHR) carries
its **account handoff**: the associated account and provider, the effective
allowed providers and accounts, and the exposure record. It is written when the
session starts and again whenever it changes, so replaying the recording
reconstructs it as replaying it reconstructs the account lineage. Every operation
that moves or copies a session reads the handoff from that one data package:

- A leadership migration (`ah agent command switch-os`) flushes the session's AHR
  to the server before it confirms, and the target's continuation binds the
  handoff that the flushed recording carries
  ([Session Leadership Migration](Session-Leadership-Migration.md) § Migration
  Flow, steps 1 and 6).
- A seed takes the handoff from the AHR it already imports, as of the cut. It makes
  no other read of the parent's server for the handoff and keeps no connection to the
  parent's executor, so there is no case of a parent's server that answers the AHR
  download and not the handoff. The seed's other read of that server, the parent's
  session view, names the parent's agent and carries none of the handoff. A parent of
  this machine's daemon and a parent on another server hand over the same set,
  because they hand over the same recording. The seeded row inherits the handoff's
  account and exposure as a migrated session's continuation does, and the launch
  re-binds them within its own repository policy.
- What migration carries and a seed does not: the working tree (a seed runs in its
  own working directory), the execution epoch and the leases (the parent keeps
  running).

A branch pushed to VCS, with or without unpersisted patches, does not carry the
exposure: it carries the tree, not the resources the transcript saw (a repository
that was parked or removed, or whose history came from the parent's own parent, leaves
no trace in it).

_Approved 2026-12-04 by ZK (record 20: exposure travels in the AHR; it decides rotation eligibility)._
_Approved 2026-12-05 by ZK (record 21: the seed's other read)._

A recording that carries no account handoff, such as one written before the
recording carried it, is no source of the exposure. A seed from it and a leadership
migration of its session are refused, with an error that says the recording carries
no account handoff, and the exposure is not derived from anything else (the
parent's row in a daemon database, the account a server's session view names).
_Approved 2026-12-05 by ZK (record 22: a recording without an account handoff is refused, with no compatibility path)._

A recording that `ah session import` converts from an agent's native session file
carries an account handoff, so a seed from an imported session proceeds like any
other. The handoff is that of a session with no account: no associated account, no
allow-list, and an empty exposure set, with the import's workspace facts
([Fleet Session Archive](Fleet-Session-Archive.md) § 3, "The frames of an imported
session"). The refusal above applies to every other recording that carries none.
_Approved 2026-12-07 by ZK (record 24: an imported session's recording carries an account handoff)._

**Where `--json` reports the coverage.** A seeded launch's `--json` output is the
launcher's usual single JSON object, which gains two fields: `seededFrom`, the
import record (the fields the seeded session's record holds under that name), and
`coverage`, the import's coverage. No line of its own is printed, with or without
`--detach`, so a `--detach --json` caller reads one document: the detach payload
of [Auto-Daemonization](Auto-Daemonization.md) § "The same coordinates for a
machine caller" with these two fields beside its own. The fields report the
preflight of the process the caller ran; a detached run plans the seed again when
it starts, so the seeded session's record names the cut it was written from. A
foreground seeded launch prints no JSON object, because its stdout is the agent's
output, so it reports no coverage on stdout and no seed line; the coverage stays in
the seeded session's record, and a lossy seed's notice still goes to stderr.
_Approved 2026-12-03 by ZK (a foreground seeded launch's --json coverage)._ This replaces the separate stdout line
`{"seededFrom": …, "coverage": …}` that FM2 slice S3 printed before the launch's
other output (FM2 Spec Changes record 18).
_Approved 2026-12-01 by ZK (where --json reports a seed's coverage)._

## What a Persistent Agent May Assert

**A persistent agent that is wrong is worse than none**, because whoever forks or
consults it inherits its errors as background knowledge with no visible
provenance. Its claims therefore carry a citation discipline:

- Answers **cite artifacts**: session IDs, commit SHAs, file paths, milestone IDs.
  A claim that cites an artifact can be re-derived from the artifact.
- What it holds is `Trust::External` with respect to whatever it read. Agent prose
  and repository content do not become substrate-authored by passing through it.
- It must be able to say **"I do not know"**. An oracle that always answers is an
  oracle that guesses, and a guess inherited by a fork is indistinguishable from a
  fact.

## Cost

A persistent agent is the most expensive shape in the system if left alone. Two
separate things go wrong.

**Lifetime cost grows faster than its input.** Context grows roughly linearly in
what the agent consumes, and every turn re-reads the whole accumulated prefix, so
cost over its life is _quadratic_ in input volume. Prompt caching changes the
constant and not the shape: a cache read is a fraction of base input price, which
buys a discount on a curve that still bends upward. Only a ceiling on context makes
the cost linear. "The context window has not filled yet" is therefore not a reason
to defer compaction — by the time the window binds, most of the money is spent.

**Sparse use makes caching work against you.** A large-context agent consulted
further apart than the cache lifetime pays a cache _write_ on its entire prefix for
each use, and a write costs more than uncached input. The cache lifetime is a
per-provider, per-agent fact recorded in
[Prompt Caching](3rd-Party-Agents/Prompt-Caching.md); where an agent lets Agent
Harbor choose it (Claude Code's `CLAUDE_CODE_PROMPT_CACHE_TTL`), a persistent agent
is launched with the long lifetime unless its part declares
`cache_lifetime = "short"`, which an instance asked often enough to keep the
short-lived cache warm does because short-lived writes cost less. Its forks and
rebuilds are launched with the same setting, since the lifetime is written into
each request's cache directives and a fork that changed it would not reproduce
the parent's request.

**A fork inherits the parent's context, so the parent's size is a tax on every
fork.** This is the binding constraint. A fork's window is reduced by whatever the
parent carries before it reads a single file, so a parent at eighty per cent
occupancy is individually healthy while producing forks with no room to work. The
usual policy of compacting when nearly full is precisely wrong here: the ceiling is
_the window minus what a real fork needs_, not a fraction of the window.

Every persistent agent's cost — its own turns, its forks, its rebuilds — is
measured from provider usage data by the proxy, attributed by handle, and reported
with cache reads and writes separately
([LLM Request Capture → Cost and cache accounting](LLM-Request-Capture.md#planned-changes-cost-and-cache-accounting)).

## Bounding an Accumulating Agent: Compaction

Deliberately not clever:

1. The agent accumulates until its context reaches a configured token budget.
2. On reaching it, it compacts, with instructions.
3. It continues.

No adaptive sizing, no tracking which inputs turned out to be valuable, no compaction
scheduled around anticipated forks. Each is defensible and none earns its mechanism:
one number is predictable, tunable, and fails visibly. Choose it from the fork
constraint above.

**The compaction carries instructions** because compaction is lossy in a direction
nobody chooses, and the instructions aim the loss. They push the compacted form
toward **references instead of recollection** — an issue filename rather than the
issue's argument, a commit SHA rather than a description of the diff — the same
discipline as the citation rule above. On wakeup the agent **re-reads the files its
compacted context points at** instead of trusting what it remembers about them, so
compaction costs a re-read rather than a fact. Anything noticed but never written
down is still gone at the budget boundary; the mitigation is writing it down.

**Triggering compaction is substrate work, per agent.** Compaction is a client-side
operation on a client's own context and is largely not expressible in the LLM API
stream: the Active Proxy cannot cause one. No surveyed agent exposes compaction as a
tool its model can call, so a budget cannot be enforced by the agent itself. The
table records what the `agent_compaction` end-to-end tests established against the
pinned versions (Claude Code 2.1.272, Codex 0.154.0, Gemini CLI 0.40.1), real
binaries against the scenario mock:

| Agent           | How the substrate triggers it                                                                                                                           | How it carries the instructions                                                                                                                                                                                     | How it observes one                                                                                                                                                                                |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Codex CLI**   | `/compact` typed into the session's pty; `thread/compact/start` (`threadId` only) where the app-server runs the session; programmatically `Op::Compact` | At launch only: `compact_prompt`, which **replaces** Codex's summarization prompt and applies to every local compaction, manual and automatic. Read only by local compaction (see below)                            | `PreCompact` and `PostCompact` hooks (with `trigger`), run only once trusted: the launch passes their trust hash with them; the `contextCompaction` thread item (`thread/compacted` is deprecated) |
| **Claude Code** | `/compact <instructions>` typed into the session's pty                                                                                                  | Per call, as the command's argument, appended to Claude Code's summarization prompt as "Additional Instructions"; the `PreCompact` hook reports them as `custom_instructions`. An automatic compaction carries none | `PreCompact` (`trigger`, `custom_instructions`) and `PostCompact` (`trigger`, `compact_summary`) hooks                                                                                             |
| **Gemini CLI**  | `/compress` (aliases `/compact`, `/summarize`) typed into the session's pty                                                                             | None: the command takes no argument and there is no compression-prompt setting                                                                                                                                      | `PreCompress` hook (`trigger`) for the start — fired before every automatic compression **check**, most of which compress nothing; the TUI's compression notice for the end (no end hook)          |

Claude Code's manual `/compact` accepts exactly the instructions this policy needs
([Claude-Code-Hooks.md](3rd-Party-Agents/Claude-Code-Hooks.md)). Since the
instructions are fixed by the instance rather than composed per compaction, a
launch-time setting such as Codex's `compact_prompt` serves as well — written as a
complete summarization prompt, because it replaces Codex's own. Codex uses it only
for local compaction. Codex decides by provider alone: its built-in OpenAI provider
(whatever base URL it is pointed at) and Azure's Responses endpoint compact
**remotely**, every other provider locally. A remote compaction is, by default in
0.154.0, a Responses request whose input ends with a `compaction_trigger` item and
whose answer is one opaque `compaction` item; with the `remote_compaction_v2`
feature disabled it is `POST /responses/compact`. Neither reads `compact_prompt`, so
a proxy can _observe_ such a compaction (Agent Harbor's records it as one) but
neither initiate nor aim it. Agent Harbor's own Codex launches pointed at an API
server select custom providers (the TUI's `agent_harbor`, `codex exec`'s
`agent_harbor_openai_http`) and so compact locally; the capability is read from the
command line a launch actually built. The verb is not guessable across agents, so
the table is a survey to extend per agent.

The substrate observes every compaction, the ones it triggered (`manual`) and the
ones the agent starts at its own threshold (`auto`), and records each as a session
event of kind `compaction`: its trigger, the instructions it carried, its start and
end, and the context tokens before and after — the prompt tokens of the last turn
request before it and of the first turn request after it, from the typed usage the
proxy records, with the compaction's own requests left out on both sides.

An agent, with its provider, can host a budgeted accumulating agent only if the
substrate can both trigger a compaction and carry the instructions; any other is
refused at creation, naming what it lacks: Gemini CLI on any provider and Codex on a
remote-compaction provider lack carried instructions, and an agent outside the
survey lacks both. The per-agent driver that triggers and observes compaction
(`ah_agents::agent_compaction`) and the tests that establish each row against a real
binary are substrate work owned by the
[implementation plan](../milestones/2026-10-06-Enabled-Practices.milestones.org)
(EP16).

## Bounding a Materialized Agent: Edits and Rebuilds

A materialized agent's context is a **synthetic session**: Agent Harbor writes a
native session file in which the agent has read the artifact in full (a `Read`
tool call and its result, via the existing session writers), and launches nothing
until a question arrives. When the artifact changes, the change is appended to that
session as a **synthetic edit** — the tool call the agent's own edit tool would have
produced — rather than by re-reading the file. The session writers can only inject
a message today; appending a synthetic `Read` or edit is new work per agent, and an
agent without it cannot host a materialized agent and is refused at creation.

The **artifact** is a named file, with its revisions, that the server holds for the
workspace, named by the part's `artifact` and written by the instance's own
maintainer. It is materialized into the session's working directory and never
committed to a repository, so maintaining it creates no commits and needs no
branch.

An edit appended to the session never invalidates the cached prefix, wherever in
the artifact it lands: the session grows only at its end. Position in the file
matters only when the session is rebuilt.

Rules:

- **One synthetic edit per artifact revision.** All hunks between two revisions
  form a single edit block. Providers look back only a bounded number of content
  blocks for an earlier cache entry (about 20 for Anthropic); many small edit
  blocks appended between two questions would push the last cached prefix out of
  reach and turn the next question into a full cache write.
- **Rebuild** — write a fresh synthetic session from the current artifact and
  move the handle — when any of these holds:
  - the cache has expired or been observed missing (from the proxy's cache
    accounting), since the next question pays a full write either way;
  - the edit log exceeds the part's `max_edit_percent` of the artifact's size,
    because the model must apply the edits mentally and accuracy degrades as they
    accumulate;
  - anything in the [prefix-breaker list](3rd-Party-Agents/Prompt-Caching.md) for
    the agent has changed: agent version, model, tool set, environment.
- **A fixed environment.** The session lives in a dedicated working directory with
  no Git state, under a fixed agent version, model, tool and MCP configuration and
  credential account, because several agents put the working directory, Git status
  and date in the cached prefix. Questions always run there, never in the asker's
  environment.
- **A size budget on the artifact**, set by the instance, keeps every fork's
  inherited context small.

## Ad-hoc Instances

☐ A fleet manager may start a persistent agent without a practice when it sees the
need: an expert on one subsystem that several campaigns keep asking about, or a
reader of one long investigation that other agents should consult instead of
repeating it ([Manager Agent → The fleet manager](Manager-Agent.md#the-fleet-manager)).

```text
ah session new --name <NAME> --description <TEXT> --prompt-mode fork \
               --persistent [--feed workspace] [--seed-from <SESSION_ID>] \
               [--context-token-budget <N>] <TASK>
```

- `--persistent` asks the server to keep the session under this spec's
  [Lifecycle](#lifecycle): one session per handle, owned under the supervision lease,
  woken by its feed if it has one, suspended rather than ended. Its owner is the
  principal that started it, not a practice.
- An accumulating ad-hoc instance requires `--context-token-budget`, by the same rule
  that refuses an unbudgeted accumulating part; a materialized one is not offered
  ad hoc.
- `ah session list` marks it "ad-hoc oracle, started by <principal>"; its owner
  retires it with `ah session stop @NAME`, which suspends it with its checkpoint as
  retirement does for a practice-owned instance, and `--reset` discards it.
- Its cost is attributed to its handle like any persistent agent's, so the operator can
  see what each oracle costs against how often it is asked.

## Lifecycle

For each instantiation scope in which its Extension is effective, the server
maintains **exactly one** session per persistent-agent part:

- **Creation.** If no session is bound to the owner key, create one through the
  ordinary task path with a persisted launch intent and idempotency key, so a crash
  during creation cannot produce a second session; then claim the handle.
- **Single owner.** At most one server drives a persistent session, enforced by the
  session-supervision lease and fencing epoch; a heartbeat alone never implies
  ownership, and a takeover fences the previous owner first.
- **Waking.** An accumulating agent with feed events past its consumption
  checkpoint is woken by `Session.deliver` to the same session — never a fresh task.
  A caught-up agent is dormant, not completed.
- **Checkpointing.** Feed progress is acknowledged only by the agent's durable
  consumption checkpoint. After a restart, unacknowledged events are redelivered and
  interventions are deduplicated by event and recipient.
- **Retirement.** When the owning Extension stops being effective, stop delivering,
  let the current turn finish, suspend the session with its checkpoint retained,
  and leave the handle with the suspended session. Re-enabling resumes the same
  session from the checkpoint. Only an explicit reset discards it.
- **Pause.** A user may pause a persistent agent with `ah session pause @NAME`.
  While paused it receives no deliveries and is not rebuilt; unread events wait
  past its checkpoint and are delivered on `ah session resume`. Questions are still
  answered, from forks of the session as it stands. Reconciliation never resumes a
  paused agent, and `ah session stop` and `cancel` on one are refused, naming the
  owning practice, because only retirement or a reset ends it.
- **Authority.** Every turn and fork runs as the owning Extension's execution
  principal ([Server-Initiated Workflows](Server-Initiated-Workflows.md#rules-for-server-initiated-work))
  with the capability grants a human-launched session of the part's role would
  need; a part whose role needs a grant the Extension's effective envelope lacks
  is not created and is reported as blocked.

Ownership, reconciliation and retirement follow the rules for practice-owned
resources in
[Enabled Practices](Enabled-Practices.md#practice-owned-server-resources). Owned
sessions are listed as "managed by practice <title>" by `ah session list` and
`show`, the WebUI and the TUI.

## Risks

- **A wrong oracle propagates** through every fork and every consultation.
  Mitigated by citation and "I do not know"; not fully solved.
- **Compaction and edit logs are lossy or degrading in directions nobody chooses.**
  Mitigated by references-not-recollection and by rebuilds; not solved for what was
  never written down.
- **Caching assumptions rot.** Agents change what they put in the prefix between
  versions. The prefix tests run against each supported agent version, and a failing
  one is a cost regression, not a curiosity.

## Acceptance Criteria

- A handle resolves wherever a session ID is accepted, is listed with its
  description, and follows a rebuild atomically.
- A fork-mode session answers `ah session prompt` from a fork whose first request
  reproduces the parent's prefix, and the parent's next request contains neither the
  question nor the answer; `--btw` does the same for a turn-mode session and
  `--inline` the reverse.
- One session per owner key survives concurrent creation, restart, two-server
  takeover, retirement and re-enablement, with no lost or duplicated feed event.
- A materialized agent folds each artifact revision into one synthetic edit, and
  rebuilds on cache expiry, edit-log growth and prefix-breaker changes, in a
  working directory with no Git state under a pinned agent, model, tool and MCP
  configuration and account.
- An accumulating agent is created only on an agent and provider that can trigger
  compaction with instructions, and compacts on reaching its budget.
- A seeded session starts with the parent's history, and the parent's next
  request contains nothing from it.
- A paused persistent agent receives no deliveries until resumed and still
  answers questions.
- Cost per handle is reported with cache reads and writes separated.

## Related Specifications

- [Spec Index](Spec-Index-Agent.md) and the [fleet manager](Manager-Agent.md#the-fleet-manager) — instances; [Coordinator](Coordinator-Agent.md) — superseded
- [Extensions → `[[persistent_agents]]`](Extensions.md#persistent_agents)
- [Enabled Practices](Enabled-Practices.md)
- [Server-Initiated Workflows](Server-Initiated-Workflows.md)
- [Prompt Caching](3rd-Party-Agents/Prompt-Caching.md)
- [LLM Request Capture](LLM-Request-Capture.md)
- [Session CLI](CLI/session.md)
- [Implementation plan](../milestones/2026-10-06-Enabled-Practices.milestones.org)
