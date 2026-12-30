---
title: Proxy-Driven Command Routing (shared command allowlist)
status: Draft
last_updated: 2026-07-08
---

<!-- cspell:ignore cmdtrace argv posix libuv realpath dirname passthrough -->

# Proxy-Driven Command Routing

## Summary

Agent Harbor's SSH-remote (in-place) sessions run a coding agent locally while
forwarding **its declared tool commands** to a remote host, so file edits and
command side effects land on the real remote filesystem. The mechanism that
decides _which_ of an agent's many `exec`/`posix_spawn` calls to forward is a
**per-command allowlist**: the command-trace shim (`LD_PRELOAD`) rewrites an exec
into `ah agent record --passthrough …` (routed to the remote command-exec
daemon) **only** when the rendered command matches an allowlist entry; every other
exec runs locally.

Today the allowlist exists only on the **ACP** path, populated by the ACP client
from `session/update` / `session/request_permission` frames. Agents driven over
their **native TUI** (no ACP) instead use "route-everything" passthrough, which
forwards _every_ exec — including the agent's own launch machinery. That breaks a
class of agents (see [Motivation](#motivation)).

This spec generalizes the allowlist so it is **sourced from the LLM API proxy**
(the MITM sees each `tool_use` in the model response before the agent executes it)
and is therefore available on **both** paths to every agent whose provider traffic
the proxy observes. It extracts the
allowlist management + matching into a **single reusable module** shared by the
shim (reader/matcher), the ACP client, and the proxy (writers); adds
**consume-on-match** so an entry is removed the instant its exec is routed; and
specifies a **happens-before handshake** that closes the population/execution
race.

Related specs: [Command-Execution-Tracing.md](Command-Execution-Tracing.md) (the
shim/proto/server), [LLM-Request-Capture.md](LLM-Request-Capture.md) (the MITM +
`tool_use` extraction), [AHR-Event-Fusion.md](AHR-Event-Fusion.md) (the proxy's
`ExpectedEvent`/`tool_use_id` — the _earliest_ observation, which this design
reuses to drive routing, not just snapshot correlation), and
[SSH-Remote-Sessions.md](SSH-Remote-Sessions.md).

## Motivation

On the native-TUI path there is no ACP channel, so routing works by
"route-everything": the shim forwards every exec the agent process makes. That is
correct only when the agent's only meaningful execs are its declared tool
commands. But agents also `exec` as part of **bootstrapping themselves** —
relaunching their runtime, resolving their own paths, opening their provider
connection — and those MUST run locally. Route-everything captures them too,
which fails three agents in three different ways (all green or able to pass over ACP,
all blocked natively):

- **gemini-native — runtime relaunch.** gemini-cli re-execs its own Node brain
  (`node … gemini.js`, the process that makes the LLM calls). Route-everything
  ships that relaunch to the remote daemon, where it runs in a bare env (no
  provider base URL / no connect-redirect) and **hangs**.
- **grok-native — static-pie + whole-process remoting.** grok-build is a
  static-pie binary (LD*PRELOAD can't interpose it; redirected via `HTTP(S)_PROXY`
  env) that relaunches, so route-everything sends grok's \_entire* process to the
  remote daemon, where the shim-preserved provider env (which lives only in the
  local process `environ`) is not present → grok dials its real provider with no
  creds and **hangs**.
- **cursor-native — launch-helper stdout eaten.** cursor's bash wrapper computes
  its launch paths via command substitution (`SCRIPT_DIR="$(dirname "$(realpath
"$0")")"`). Route-everything forwards those `realpath`/`dirname` helpers to the
  remote daemon, which runs each under a PTY and **consumes its stdout**, so the
  wrapper's `$(…)` reads empty → the node launch collapses → cursor never starts.

The through-line: in every case an exec that was part of the agent
**bootstrapping itself** got routed remote. The native path has no signal that
distinguishes "the agent is bootstrapping" from "the agent is running its declared
tool command." The ACP allowlist _is_ that signal — it just needs a source that
exists for native agents too. The LLM proxy is that source.

## Design

### The single signal: the proxy's `tool_use`

For every agent, the earliest observation of the exact command it is about to run
is the `tool_use` (a.k.a. tool call / function call) in the **model response**,
seen by the AH-owned TLS MITM before the response reaches the agent. The proxy
already extracts this for request-capture (see LLM-Request-Capture.md). We reuse
that observation to populate the routing allowlist. Consequently:

- **route-everything is retired** as the native routing strategy for every agent
  whose provider traffic the proxy observes; those native agents run in allowlist
  mode like ACP agents. A launch the proxy does not observe (an agent with no
  production capture route, or a remote-mode device-relay launch, per
  [LLM-Request-Capture.md § Monitoring Capability Model](LLM-Request-Capture.md))
  has no allowlist source and stays on route-everything.
- The per-agent native heuristics it required — route-everything itself, gemini's
  `QWEN_CODE_NO_RELAUNCH`-style relaunch flags, grok's static-pie proxy-env
  plumbing into remote spawns, cursor's argv[0] handling — are **replaced by one
  principled mechanism**. (The shim's real-exec-target fix and the connect-redirect
  provider path remain; they are orthogonal.)

### Shared module: `cmdtrace-allowlist`

Extract today's allowlist logic (currently split between
`ah-agents/src/acp_session.rs` for population and
`ah-command-trace-shim/src/passthrough.rs` for matching) into one crate/module
linked by the shim, the ACP client, and the proxy. It owns three things:

1. **Entry model.**
   ```
   struct AllowlistEntry {
       // The tool action the entry authorizes: its identity.
       tool_use_id: String,    // the provider's tool_use id (the ACP tool-call id where the
                               // provider's is not visible)
       // The canonical command signature to match an intercepted exec against.
       command: String,        // the declared shell command (normalized)
       // Optional disambiguator (used by matching, not required):
       cwd: Option<PathBuf>,
       expires_at: Instant,    // bounded lifetime (see GC)
   }
   ```
2. **Management.** `insert(entry)` (idempotent by `tool_use_id`), `take_match(&Rendered)
-> Option<AllowlistEntry>` (match **and consume**), `gc(now)` (drop expired).
   An insert naming a pending entry's id corroborates that entry and adds none; one
   naming an id already consumed is refused, because the set remembers each consumed
   id until its entry's `expires_at`; distinct ids are distinct entries even when
   their signatures are equal. The signature is what an exec is matched against,
   never the entry's identity.
   The set is normally size 0–1 (one pending tool command) and never grows
   unbounded because of consume-on-match + GC.
3. **Matching algorithm.** Render an intercepted exec (`argv` after the shim's
   real-exec-target normalization) into a canonical command string and compare it
   to entries. Must tolerate the transforms an agent applies between the model's
   `tool_use` string and the actual `exec`:
   - shell wrapping: `sh -c "<cmd>"` / `bash -lc "<cmd>"` ↔ `<cmd>`;
   - whitespace / quoting normalization;
   - a leading `env VAR=… <cmd>` prefix;
   - **top-level vs transitive** (see below): only the top-level exec whose
     rendered command matches an entry is a routing decision; its transitive
     children are already on the remote and inherit it.
     Matching is **signature-based, not string-equal**. The normalization set is the
     module's core; it is covered by unit tests, but the ground truth is the
     **real-agent SSH matrix integration cells** — each supported agent actually
     running its declared tool command and landing the marker on the remote FS. We
     don't over-engineer the matcher in isolation: if the declared command matches
     end-to-end for every real agent, it's correct.
   - **Shielded values (☐ planned).** Entries hold the shielded command. Before
     matching, the routing service has the proxy shield the rendered exec with the
     session's placeholder map, so a command that the agent runs with a rehydrated value matches
     its entry, and no plaintext secret enters the allowlist, its logs or its
     persistence. The map stays with the proxy side and is never handed to the shim.
     When a value in the exec can't be mapped to exactly one placeholder, or the
     proxy or its map is gone (a restart), while an entry with a placeholder waits,
     the match is refused with a named error, and the command doesn't fall back to
     running locally. _Design choice, 2026-12-23._

Both writers and the reader link the same module, so the write format and the
match logic can never drift.

### Transport: server-owned allowlist with atomic match-and-consume

Consume-on-match makes a plain shared file racy (the reader would have to rewrite
it). Instead the **authoritative allowlist lives in the command-exec / session
service** the shim already talks to. The shim, at each exec decision, issues a
`match_and_consume(rendered_signature) -> Route | Local` RPC; the service
atomically matches, removes the entry on a hit, and answers (☐ planned: a third
answer, `Refuse`, see [Corner cases](#corner-cases)). Writers (ACP client,
proxy) call `insert(entry)` on the same service.

- Atomic match+remove eliminates any file race and gives consume-on-match for
  free.
- One authority, many clients (shim in the agent process; ACP client and proxy as
  writers) — no cross-process file consistency to manage.
- This **replaces** the current file-based `AH_CMDTRACE_ALLOWLIST_FILE` mechanism
  outright — there is no separate file path to keep in sync (re-reading a whole
  file on every exec, with no way to consume, was both racy and wasteful). The
  service is the only mechanism.

### Happens-before handshake (race avoidance)

The population must be visible to the redirector **before** the agent can exec the
tool. Because the agent cannot execute a tool until it has received and parsed the
model response, the proxy enforces this ordering in its response path:

1. On detecting a **complete** `tool_use` block in a model response, extract the
   command(s).
2. `insert(entry)` into the allowlist service and **await ack** (durably
   registered).
3. **Only then** forward the response bytes to the agent.

For streaming responses (SSE), gate on the _complete_ `tool_use` block before
releasing that block downstream; a partial tool_use never reaches the agent ahead
of its allowlist entry. The ACP path already has this ordering intrinsically
(append driven by `session/update` / `request_permission`, both of which precede
the agent's exec).

### Sourcing per path (they compose)

| Path                   | Source of the entry                                                                                                |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------ |
| Native TUI (any agent) | proxy `tool_use` in the model response                                                                             |
| ACP                    | `session/update` / `tool_call` / `request_permission` frames (existing), AND the proxy `tool_use` as corroboration |

Sources coexist because `insert` is idempotent by `tool_use_id`. The proxy source is
the primary one; ACP frames corroborate where present (and remain the source
for any agent whose provider traffic is not proxied).

### Sources compose; the capture decides the mode

The proxy `tool_use` is the source for every launch whose provider traffic the
proxy MITMs, and ACP `session/update` frames corroborate where present. Both
simply call the idempotent `insert`. Whether a native launch runs in allowlist
mode follows from its capture and nothing else: a launch the proxy observes gets
the proxy-populated allowlist, and one it does not observe has no allowlist socket,
which the shim treats as route-everything. There is no per-agent capability flag
to configure. A non-match is not a per-agent property — see corner cases, where
the planned refusal of a missed shell command is the one behaviour that is
switched on per agent.

## Corner cases

- **A non-match is normal — not an error, not a flag.** The agent execs many
  commands that are not its declared tool command (its runtime, `git`, `ripgrep`,
  path helpers, …); those correctly **do not match** and run local. That is the
  entire point of the allowlist. The only failure mode to worry about is a matching
  **bug** — the declared tool command failing to match its own `tool_use` entry.
  The command then runs local, and on a session whose tools belong on another
  machine its side effect lands on the launcher's host instead: a miss is not
  safe, it is wrong-host execution. The real-agent integration cells catch such a
  bug through their remote-FS / no-local-leak assertions, after the fact; a miss
  never mis-routes an unrelated exec to the remote. No per-agent "unmatchable"
  concept exists.
- **A shell that matches nothing while a tool command is waiting** (☐ planned).
  The service answers `Refuse` instead of `Local` when all of these hold: the
  exec starts a shell command, its working directory is inside the session's
  workspace, the session's tools belong on another machine, and an entry that
  the proxy observed for this session is still waiting. The exec then fails with an
  error that shows the shell command and the waiting entry, both redacted. Every
  other non-match runs local as described above, so a `git` or `ripgrep` that is
  started directly is unaffected. _Design choice, 2026-12-28._
  The refusal is switched on for an agent only after entries expire as described
  below and after its real-agent integration cells, configured hooks and status-line
  commands included, show that no other shell runs while a tool command waits.
- **Top-level vs transitive.** One tool command may fork a process tree
  (`npm test` → node → workers). Only the top-level exec matching the entry is the
  routing decision; children run on the remote already. Mirrors AHR-Event-Fusion's
  top-level/transitive snapshot rule; the module keys the decision on the entry
  match, not on every descendant exec.
- **Parallel / multiple tool_uses in one response.** Insert all of them; each is
  its own entry and is independently consumed on match, so two calls of the same
  command route two execs.
- **The agent never runs the tool** (changed its mind, or the tool is in-process).
  Entries carry a bounded `expires_at`; `gc` drops unmatched entries after a short
  window so the set cannot grow.
- **In-process tools (no exec).** If an agent performs its tool via an in-process
  syscall (e.g. cursor's Node `fs.writeFile`, no subprocess), there is no exec to
  intercept regardless of allowlisting. That is an orthogonal problem (needs FS
  forwarding, not command routing) and is out of scope here; the **command** case
  — which grok/gemini/cursor's shell tools use — is fully covered.
- **Security posture (a benefit).** Allowlist-by-default means only declared tool
  commands are ever routed to the remote; the agent's launch machinery and any
  undeclared exec stay local. This narrows what the remote executes and is a
  strict improvement over route-everything.
- **Streaming edge:** if the model emits text after the tool_use in the same
  stream, only the tool_use block gates; subsequent text streams normally.

## Non-goals

- FS forwarding for in-process (non-exec) tool writes (separate mechanism).
- Changing the connect-redirect / CA-injection provider path (orthogonal;
  see LLM-Request-Capture.md).
- Removing the ACP allowlist source — it is retained and corroborates.

## Milestone plan (M20)

1. **Extract** the shared `cmdtrace-allowlist` module (entry model, management,
   matching) from `acp_session.rs` + `passthrough.rs`; migrate the ACP path onto
   it with **no behavior change** (regression: existing ACP-green cells stay green).
2. **Server-owned allowlist** with atomic `match_and_consume` + `insert`; shim
   uses the RPC; add **consume-on-match**. (Regression: ACP cells still green;
   verify the marker/consumption change does not break claude's many-exec case.)
3. **Proxy-sourced population** + happens-before handshake in the MITM response
   path (streaming-aware).
4. **Prototype**: green **gemini-native** through the proxy-sourced allowlist
   (retire route-everything for it), proving launch-machinery runs local and only
   the tool command routes remote (hermeticity + marker on remote FS).
5. **Extend** to grok-native and cursor-native (their launch machinery now runs
   local; grok's provider env no longer needs remote-spawn propagation; cursor's
   `realpath`/`dirname` return real stdout).
6. **Migrate** qwen-native/codex-native off the bespoke route-everything
   assumptions onto the same allowlist for uniformity (no behavior change).

### Verification bar

- gemini-native / grok-native / cursor-native green through the shared
  proxy-sourced allowlist (marker + daemon nonce on the real remote FS, no local
  leak, loopback-only).
- No regression: all currently-green real-agent + mock cells; the shim/proto/server
  and ah-agents unit suites; the allowlist module's unit tests (matching;
  consume-on-match; GC; happens-before ordering).
- Native route-everything retired for every agent the proxy observes (the shared
  allowlist is their sole native routing strategy).
