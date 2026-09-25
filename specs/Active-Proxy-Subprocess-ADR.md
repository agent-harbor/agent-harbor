---
title: ADR — Active Proxy v1 Subprocess Extension Boundary
status: Accepted
date: 2026-08-26
---

<!-- cspell:words authoring NDJSON prewarm QuickJS Wasmtime -->

# ADR: Active Proxy v1 Subprocess Extension Boundary

Status: Accepted

## Context

Active Proxy must inspect a completed provider-neutral output item and may
propose a deterministic technical correction before a third-party agent sees
the item. Plugin authors need a programmable boundary, but loading arbitrary
extension code or a general language runtime into the latency-sensitive LLM
proxy would enlarge its memory-safety, packaging, and failure surface.

The extension boundary also cannot be a token or transport-frame hook. Provider
protocols repeat tool-call arguments across deltas and terminal events. Exposing
one changed representation before all representations are available could
produce a stream no provider emitted and would make atomic rollback impossible.

## Decision

Active Proxy v1 uses a dedicated, versioned, any-language subprocess ABI. The
foreground proxy embeds the reusable Rust `PluginHost` abstraction and prewarms
one persistent child per selected plugin and agent session during session
preparation. Runtime evaluation performs one RPC per complete eligible logical item and never per token, delta, SSE event, or WebSocket frame.

The host, not a plugin, owns proposal validation, explicit mutator order,
private candidate revisions, authority checks, final validators, atomic
commit/rollback, action registration, and provider-shaped encoding. A plugin
returns typed decisions and replacements; it cannot write downstream wire
frames directly.

Packages use the existing Extensions/Marketplace catalog, install, enablement,
grant, update, revocation, and notification plane. After that management plane
resolves an immutable session launch plan, response items travel on one direct,
bounded channel between the foreground proxy and each selected plugin child.
They do not traverse the daemon-owned UI host, UI Plugin Protocol, standalone
host service, or global plugin-manager request queue.

Cold startup is excluded from the response critical path and reported
separately. One warm no-op child evaluating one complete 64-KiB item has a
release budget of 5 ms p95 and 20 ms p99 on Linux x86-64, macOS arm64, and
Windows x86-64. The off path starts no plugin, builds no transform buffer, and
performs no transform-specific allocation.

## Runtime alternatives

All candidates remain valid plugin implementation languages. The decision is
about the host ABI, not a ban on any language.

| Candidate                               | Authoring advantages                                                                                  | Why it is not the v1 host ABI                                                                                                                                |
| --------------------------------------- | ----------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Any-language subprocess                 | Works with existing language toolchains; isolates crashes and runtime heaps; one stable wire contract | Pays process/IPC, packaging, supervision, and OS-sandbox costs                                                                                               |
| Python adapter or embedding             | Familiar automation ecosystem and formatter/parser libraries                                          | CPython distribution, dependency isolation, native extensions, memory, startup, and GIL/concurrency behavior become proxy product concerns                   |
| JavaScript/QuickJS adapter or embedding | Familiar to tool authors; Node subprocesses work now; QuickJS is compact                              | Node-class process cost or a second QuickJS module/compatibility/sandbox surface must be owned and secured                                                   |
| Lua adapter or embedding                | Small runtime and intentionally embeddable C API                                                      | Packaging, typing/tooling, module policy, and removal of unsafe libraries require a maintained bridge                                                        |
| WebAssembly component adapter           | Typed language-neutral artifacts and host-mediated imports                                            | Wasmtime/component distribution, WASI capability design, toolchain maturity, and per-session resource cost add risk before the correction contract is proven |

No Python, JavaScript/QuickJS, Lua, or WebAssembly runtime is selected for v1.
Each can implement the subprocess ABI immediately. A future adapter must expose
the same item/decision contract rather than creating a second plugin API.

## Threat boundary

A subprocess is a crash-containment boundary, not a security sandbox. A native
child can exercise whatever ambient authority the operating system leaves
available. Production execution therefore requires the Agent Harbor sandbox,
an explicit effective capability intersection, constructed inputs and
environment, resource limits, and platform-specific evidence.

| Surface                   | Default child view                                                                                               | Expansion rule and residual gap                                                                                                                                                                         |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Provider/item data        | Shielded complete logical item; only declared item fields; relevant declared tool schema and profile identifiers | Raw authorization headers, hidden reasoning, unrelated conversation, secret maps, and original plaintext secrets are never inputs                                                                       |
| Credentials               | None inherited                                                                                                   | A brokered credential capability must name its purpose and scope; provider credentials are never granted to correction code                                                                             |
| Filesystem                | No ambient project or home access                                                                                | Read-only, path-confined, digest-bound evidence may be brokered; repository content cannot grant it; native filesystem confinement strength varies by OS                                                |
| Network                   | Denied                                                                                                           | A separately approved broker may expose a narrow operation; ambient sockets are never implied by process isolation                                                                                      |
| Processes and executables | No child-process authority                                                                                       | A digest/version-pinned formatter or grammar tool may be brokered with fixed argv and limits; no shell string is accepted as authority                                                                  |
| Clock and randomness      | Not supplied by the protocol                                                                                     | Native kernels cannot hermetically hide every clock/random syscall on every supported OS, so untrusted native code cannot prove deterministic `silent_safe` behavior from the subprocess boundary alone |
| Project evidence          | Host-computed, typed, minimal, and digest-bound                                                                  | A plugin cannot scan the workspace to discover new authority; options may narrow but not expand evidence                                                                                                |
| Environment and locale    | Constructed minimal environment with fixed locale and no provider tokens                                         | OS/runtime metadata that survives a sandbox is treated as observable and included in conformance analysis                                                                                               |
| Diagnostics               | Bounded stderr, never protocol stdout                                                                            | Logs exclude provider content and secrets by default; truncation and crash-loop health are host-owned                                                                                                   |

Linux namespace/seccomp/landlock availability, macOS sandbox profiles and code
signing, and Windows job/AppContainer/token capabilities do not provide one
identical hermetic native-process contract. Unsupported or degraded controls
must narrow capabilities or disqualify silent correction on that platform; the
host must never claim that subprocess placement filled the gap.

## Composition and failure consequences

- Immutable observers can run concurrently outside the commit critical path.
- Mutators form one explicit, strictly sequential feed-forward order; an
  intermediate candidate is private and never released.
- Final validators may run concurrently over the same final candidate. Any
  valid block wins.
- Timeout, crash, malformed output, cancellation, stale digest, undeclared
  write, or failed validation rolls back the entire item or blocks it under an
  explicitly authorized policy. An earlier mutation is never partially kept.
- Every child has an independent bounded channel, deadline, stderr budget,
  circuit, restart generation, and process tree. A central manager queue cannot
  add head-of-line blocking to response bytes.

## Cost evidence and decision reopening

The platform-tagged `ah-active-proxy-bench` harness records distributions for:

- cold spawn plus handshake;
- warm no-op RPC;
- JSON encode and decode at 1, 4, 16, 64, and 1024 KiB;
- ordered plugin chain depths;
- concurrent isolated sessions;
- deadline enforcement, cancellation, and crash/restart.

The report explicitly excludes network latency. Cold time cannot be averaged
into warm time, and an LLM network request cannot be used as the denominator to
hide local head-of-line blocking.

The adapter decision is reopened only after both pilot plugins have production-
shaped evidence and at least one of these conditions is reproduced on a
supported reference platform:

1. the production warm 64-KiB no-op path misses either latency budget after
   transport and allocation profiling identifies language/runtime IPC as the
   dominant removable cost;
2. persistent children exceed the accepted per-session memory or process-count
   release budget under the real concurrent-session matrix;
3. packaging or sandbox gaps prevent a supported platform from running a
   signed plugin safely through the subprocess ABI;
4. authoring studies show the protocol/conformance kit is the dominant obstacle
   and a named adapter measurably improves completion/error rates; or
5. Wasm or another adapter provides materially stronger enforceable capability
   isolation without changing correction semantics.

An adapter is not selected merely because an embedded microbenchmark is faster.
It must preserve the dedicated contract, pass security and fault conformance,
and improve an end-to-end pilot dimension enough to justify another maintained
runtime.

## Rejected consequences

- Do not embed an arbitrary scripting runtime in the proxy for v1.
- Do not overload the frozen UI Plugin Protocol with correction messages.
- Do not launch one process per item or put cold startup on the response path.
- Do not treat subprocess placement as sandboxing.
- Do not route item bytes through a daemon, manager, or standalone host service.
- Do not expose partial deltas or provider-native frames to correction plugins.
