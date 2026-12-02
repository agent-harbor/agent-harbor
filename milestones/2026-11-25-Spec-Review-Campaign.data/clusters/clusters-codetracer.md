<!-- cspell:disable -->

# CodeTracer spec clusters for external review

Scope: codetracer-specs (539 md/org/txt files, ~5.5M tokens by wc -c/4), codetracer-trace-format-spec (7 files, ~35K tokens), plus a quick look at other codetracer-\* repos. Token estimates are wc -c / 4. Paths are repo-relative to the cluster's repo; files from the sibling format-spec repo are written as `../codetracer-trace-format-spec/<file>`. Primers are prepended and counted separately (primer_tokens).

## Headline findings

- 115 of the 539 files (621K tokens, 11 percent) are MCR-Stage0 landing/diagnosis logs (`*Landing*.md`, `*Diagnosis*.md`, `MW89-*`, `*Bisect*`). They are work diaries, not specs. They are deliberately **unclustered**. Note the existing `repomix-mcr` recipe globs `Multi-Core-Recorder/**` and would now pull ~2.2M tokens; it needs to be replaced by the cluster lists below.
- The CTFS container and event model is documented twice (format-spec repo vs `Trace-Files/CTFS-Binary-Format.md` + `Trace-Event-Types.md`). Cluster 1 puts both side by side so a reviewer can find contradictions.
- The Justfile recipe `repomix-codetracer-algorithms` lists `Architecture/RR-Backend-Architecture.md`, which does not exist.
- Many large files are status ledgers (`*.status.org`, `*.milestones.org`), not specs. Each cluster note says so; ledger-only clusters are separated out (names ending in `-status`, `-milestones`, `-ledgers`) so they can be skipped or run with the spec as primer.
- There is no standalone IsoNim render-stream spec: the only document is a 103K-token status ledger.
- Three single files exceed 150K (or nearly) and need a section-level splitter: `MCR-Windows-CtMcr-Port.milestones.org` (268K), `MCR-Emulator-Target-Architecture.milestones.org` (185K), `Value-Origin-Tracking.milestones.org` (130K, 180K with primer).

## Common primers

- `Glossary.md` (~10K) is the default primer. Overview primers: `Recording-Backends/Recording-Backends-Overview.md` (2.8K), `Recording-Backends/RR.md` (1.7K), `Trace-Files/Trace-Files-Overview.md` (5.4K), `GUI/GUI-Overview.md`, `Front-Ends/Front-Ends-Overview.md`. These live in no cluster of their own.
- `MCR-Recorder-Architecture-Invariants.md` (11.7K) is the MCR primer for every MCR cluster except core (where it is a member).
- There is no codetracer-wide architecture map equivalent to the platform's Platform-Architecture-Map.md; `Architecture/Component-Architecture.md` (13K, in viewmodel-architecture) is the closest. Consider authoring a ~3K map and using it as the primer everywhere.

## Summary table

| Cluster                                | Repo                      | Files |  Tokens | Primer tokens | Flag             |
| -------------------------------------- | ------------------------- | ----: | ------: | ------------: | ---------------- |
| ctfs-container-and-event-model         | codetracer-specs          |    23 | 144,564 |        15,347 | over with primer |
| ctfs-seek-reader-and-format-evolution  | codetracer-specs          |    10 | 138,872 |        40,214 | over with primer |
| trace-filters-and-recorder-conventions | codetracer-specs          |    19 | 149,134 |        12,732 | over with primer |
| smart-contract-recorders-core          | codetracer-specs          |    10 |  92,868 |        12,732 |                  |
| smart-contract-recorders-zk            | codetracer-specs          |     5 |  82,857 |        26,255 |                  |
| smart-contract-recorders-chains        | codetracer-specs          |     6 |  94,610 |        26,255 |                  |
| mcr-core-architecture                  | codetracer-specs          |     6 | 103,330 |        14,463 |                  |
| mcr-memory-and-trace-streams           | codetracer-specs          |     8 |  54,277 |        27,087 |                  |
| mcr-subsystem-status                   | codetracer-specs          |    15 |  82,407 |        21,666 |                  |
| mcr-hooking-design                     | codetracer-specs          |     5 |  50,399 |        25,549 |                  |
| mcr-hooking-ledgers                    | codetracer-specs          |     2 | 110,736 |        28,857 |                  |
| mcr-determinism-and-addresses          | codetracer-specs          |     5 | 114,664 |        21,666 |                  |
| mcr-omniscient-db-algorithms           | codetracer-specs          |     5 |  41,626 |        15,347 |                  |
| mcr-stage0-design                      | codetracer-specs          |     6 |  78,763 |        21,666 |                  |
| mcr-stage0-investigations              | codetracer-specs          |    13 |  78,905 |        49,461 |                  |
| mcr-stage0-platform-ports              | codetracer-specs          |     9 | 131,114 |        21,666 | over with primer |
| mcr-android-stk                        | codetracer-specs          |     3 |  68,499 |        21,666 |                  |
| mcr-emulator                           | codetracer-specs          |     6 | 119,306 |        21,666 |                  |
| mcr-emulator-target-milestones         | codetracer-specs          |     1 | 185,101 |        83,708 | OVER 150K        |
| mcr-integration-cli-and-diagnostics    | codetracer-specs          |    20 | 113,565 |        21,666 |                  |
| mcr-windows-native-design              | codetracer-specs          |     7 |  98,907 |        21,666 |                  |
| mcr-windows-clr-integration            | codetracer-specs          |     2 |  93,891 |        21,666 |                  |
| mcr-windows-clr-recon                  | codetracer-specs          |     1 |  72,874 |        16,944 |                  |
| mcr-windows-ctmcr-port-milestones      | codetracer-specs          |     1 | 267,735 |        21,235 | OVER 150K        |
| mcr-visual-replay                      | codetracer-specs          |    10 | 143,046 |        15,347 | over with primer |
| mcr-visual-replay-engine-validation    | codetracer-specs          |     1 |  46,679 |        31,222 |                  |
| value-origin-tracking-spec             | codetracer-specs          |     6 |  79,256 |         9,926 |                  |
| value-origin-tracking-milestones       | codetracer-specs          |     1 | 130,385 |        59,191 | over with primer |
| observability-platform                 | codetracer-specs          |     9 | 146,432 |         9,926 | over with primer |
| agent-facing-interfaces                | codetracer-specs          |    16 | 130,405 |         9,926 |                  |
| ci-platform                            | codetracer-specs          |    15 |  82,504 |         9,926 |                  |
| ci-platform-milestones                 | codetracer-specs          |     3 |  86,975 |        20,002 |                  |
| gui-panes-and-layout                   | codetracer-specs          |    30 | 123,610 |        12,650 |                  |
| viewmodel-architecture                 | codetracer-specs          |    13 | 109,043 |        12,650 |                  |
| native-backend-and-ttd                 | codetracer-specs          |     9 |  75,095 |        14,463 |                  |
| testing-conventions-and-catalogs       | codetracer-specs          |    14 |  87,845 |         9,926 |                  |
| test-runners-and-frameworks            | codetracer-specs          |    11 | 144,045 |        17,572 | over with primer |
| launcher-packaging-and-licensing       | codetracer-specs          |    30 | 122,490 |         9,926 |                  |
| browser-and-server-side-replay         | codetracer-specs          |     5 |  43,594 |        15,347 |                  |
| repo-conventions-and-refactors         | codetracer-specs          |     7 |  56,981 |         9,926 |                  |
| nim-toolchain-and-patches              | codetracer-specs          |     3 |  56,066 |         9,926 |                  |
| isonim-core-framework                  | codetracer-specs          |    24 | 118,070 |        11,292 |                  |
| isonim-editor-spec                     | codetracer-specs          |    12 | 144,058 |        18,898 | over with primer |
| isonim-editor-status                   | codetracer-specs          |     1 |  89,519 |        53,813 |                  |
| isonim-render-stream                   | codetracer-specs          |     2 | 110,333 |        18,898 |                  |
| isonim-tui                             | codetracer-specs          |     3 |  89,291 |        18,898 |                  |
| isonim-platform-hosting                | codetracer-specs          |    12 |  80,903 |        14,638 |                  |
| isonim-design-review-database          | codetracer-specs          |     1 |  46,670 |         9,926 |                  |
| native-backend-repo-docs               | codetracer-native-backend |    18 |  86,807 |             0 |                  |

## Clusters

### ctfs-container-and-event-model

- **Repo:** codetracer-specs
- **Persona / rationale:** Binary-format/storage expert: CTFS container layout, event vocabulary, internal files, compression, session manifest, plus the rejected format candidates
- **Tokens:** 144,564 (primer 15,347)
- **Primer:** `Glossary.md`, `Trace-Files/Trace-Files-Overview.md`
- **Seams:** ctfs-seek-reader-and-format-evolution, trace-filters-and-recorder-conventions, mcr-core-architecture
- **Notes:** Cluster alone 144K but 159K with primer: over budget. Includes the canonical trace-format-spec repo (6 docs). The same format is described TWICE: codetracer-trace-format-spec/{ctfs-container,trace-events,internal-files,seekable-zstd}.md vs codetracer-specs/Trace-Files/{CTFS-Binary-Format,Trace-Event-Types}.md; the reviewer should be asked to find contradictions between them (README of format-spec claims source-of-truth). Candidate-\*/Design-Exploration/Benchmarks docs are historical design exploration. Trace-Event-Types.md says authoritative definitions live in codetracer-trace-format/codetracer_trace_types/src/types.rs (not in bundle).
- **Files:**
  - `Planned-Work/Trace-Serialization-Benchmarks.status.org` (4,493)
  - `Refactoring-Plans/Streaming-Zstd.md` (8,785)
  - `Trace-Files/CTFS-Binary-Format.md` (24,867)
  - `Trace-Files/CTFS-Binary-Format.status.org` (4,299)
  - `Trace-Files/CTFS-Migration-Guide.md` (7,871)
  - `Trace-Files/Candidate-Alternative-Compression.md` (2,932)
  - `Trace-Files/Candidate-Baseline-CBOR-Zstd.md` (2,334)
  - `Trace-Files/Candidate-Columnar-Encoding.md` (5,033)
  - `Trace-Files/Candidate-Split-Binary-CBOR.md` (4,703)
  - `Trace-Files/Design-Exploration-Holistic.md` (14,190)
  - `Trace-Files/MCR-Event-Log-Stream.md` (2,477)
  - `Trace-Files/RR-Trace-Folders.md` (3,244)
  - `Trace-Files/Recorder-CTFS-Adoption-Audit.md` (8,153)
  - `Trace-Files/Session-Manifest.md` (1,364)
  - `Trace-Files/Storage-Query-Protocol.md` (1,805)
  - `Trace-Files/Trace-Event-Types.md` (6,968)
  - `Trace-Files/Trace-Serialization-Benchmarks.md` (5,885)
  - `../codetracer-trace-format-spec/README.md`
  - `../codetracer-trace-format-spec/ctfs-container.md`
  - `../codetracer-trace-format-spec/trace-events.md`
  - `../codetracer-trace-format-spec/internal-files.md`
  - `../codetracer-trace-format-spec/seekable-zstd.md`
  - `../codetracer-trace-format-spec/Trace-Filters.md`

### ctfs-seek-reader-and-format-evolution

- **Repo:** codetracer-specs
- **Persona / rationale:** Storage/algorithms expert: seek-based lazy CTFS reader, file-backed replay, format evolution milestones, trace spans
- **Tokens:** 138,872 (primer 40,214)
- **Primer:** `Glossary.md`, `Trace-Files/Trace-Files-Overview.md`, `Trace-Files/CTFS-Binary-Format.md`
- **Seams:** ctfs-container-and-event-model, browser-and-server-side-replay, viewmodel-architecture
- **Notes:** Cluster alone 138K but 179K with primer: over budget. Primer includes CTFS-Binary-Format.md (25K tokens, also counted in cluster 1) so the reader can be judged against the container; primer adds ~25K. Two \*.milestones.org files (74K tokens) are status trackers rather than specs.
- **Files:**
  - `Architecture/UI-Data-Loading-Guidelines.md` (3,646)
  - `Planned-Features/Async-Continuation-Algorithms.md` (2,876)
  - `Planned-Features/Trace-Spans.md` (3,581)
  - `Planned-Work/CTFS-Format-Evolution.milestones.org` (41,415)
  - `Planned-Work/Legacy-CTFS-Format-Cleanup.md` (1,568)
  - `Refactoring-Plans/File-Backed-Replaying.md` (12,574)
  - `Refactoring-Plans/File-Backed-Replaying.status.org` (1,916)
  - `Refactoring-Plans/Ring-Buffer-State-Introspection.md` (483)
  - `Trace-Files/CTFS-Lazy-Seekable-Coverage.milestones.org` (33,325)
  - `Trace-Files/Seek-Based-CTFS-Reader.md` (37,488)

### trace-filters-and-recorder-conventions

- **Repo:** codetracer-specs
- **Persona / rationale:** Recorder-author expert: cross-language recorder CLI conventions, trace filters contract, type representation, language-specific lightweight recorders (JS, shell, PHP, WASM, BEAM)
- **Tokens:** 149,134 (primer 12,732)
- **Primer:** `Glossary.md`, `Recording-Backends/Recording-Backends-Overview.md`
- **Seams:** ctfs-container-and-event-model, smart-contract-recorders-core, nim-toolchain-and-patches, mcr-core-architecture
- **Notes:** Cluster alone 149K but 161K with primer: over budget. Canonical Trace-Filters schema lives in codetracer-trace-format-spec/Trace-Filters.md (included via extra). Recording-Backends/Trace-Filters.md is the design discussion pointing at it.
- **Files:**
  - `Language-Support-Matrix.md` (2,468)
  - `Planned-Features/CodeTracer-Shell.md` (2,714)
  - `Planned-Features/Column-Aware-Navigation.status.org` (23,184)
  - `Planned-Features/Column-Aware-Tracing-And-Deminification.milestones.org` (11,820)
  - `Planned-Features/Nim-Compile-Time-Tracing-Milestones.md` (4,953)
  - `Planned-Features/SMT-Counterexample-And-Prover-State-Visualization.md` (1,942)
  - `Planned-Work/BEAM-Materialized-Trace-Recorder.milestones.org` (31,905)
  - `Planned-Work/CodeTracer-shell.status.org` (6,499)
  - `Recorder-CLI-Conventions.md` (8,279)
  - `Recording-Backends/JavaScript-Recorder.md` (9,754)
  - `Recording-Backends/JavaScript-Recorder.status.org` (4,445)
  - `Recording-Backends/PHP-Recorder.milestones.org` (3,279)
  - `Recording-Backends/Shell-Recorder.md` (10,116)
  - `Recording-Backends/Shell-Recorder.status.org` (4,475)
  - `Recording-Backends/Trace-Filters.md` (4,870)
  - `Recording-Backends/Trace-Filters.milestones.md` (3,838)
  - `Recording-Backends/WASM-Instrumentation-Layer.md` (2,697)
  - `Type-Representation-Guidelines.md` (7,014)
  - `../codetracer-trace-format-spec/Trace-Filters.md`

### smart-contract-recorders-core

- **Repo:** codetracer-specs
- **Persona / rationale:** Blockchain-VM tooling expert: recorder architecture guide, test-quality gaps, EVM, Solana, Move, Noir
- **Tokens:** 92,868 (primer 12,732)
- **Primer:** `Glossary.md`, `Recording-Backends/Recording-Backends-Overview.md`
- **Seams:** smart-contract-recorders-zk, trace-filters-and-recorder-conventions
- **Notes:** Most files are \*.status.org progress logs (per-milestone status), not specs; real design content is Overview + Recorder-Architecture-Guide + the short per-chain .md. Consider reviewing only the 5 .md files first (~29K tokens).
- **Files:**
  - `Planned-Features/Smart-Contract-Languages/EVM-Solidity-Vyper.md` (2,120)
  - `Planned-Features/Smart-Contract-Languages/EVM-Solidity-Vyper.status.org` (22,542)
  - `Planned-Features/Smart-Contract-Languages/Move-Sui-Aptos.md` (2,434)
  - `Planned-Features/Smart-Contract-Languages/Move-Sui-Aptos.status.org` (18,960)
  - `Planned-Features/Smart-Contract-Languages/Noir-Aztec.status.org` (5,089)
  - `Planned-Features/Smart-Contract-Languages/Overview.md` (4,975)
  - `Planned-Features/Smart-Contract-Languages/Recorder-Architecture-Guide.md` (11,354)
  - `Planned-Features/Smart-Contract-Languages/Solana-SBF.md` (2,095)
  - `Planned-Features/Smart-Contract-Languages/Solana-SBF.status.org` (14,224)
  - `Planned-Features/Smart-Contract-Languages/Test-Quality-Gaps.status.org` (9,075)

### smart-contract-recorders-zk

- **Repo:** codetracer-specs
- **Persona / rationale:** ZK-circuit/VM tooling expert: Cairo, Circom, Leo, Miden
- **Tokens:** 82,857 (primer 26,255)
- **Primer:** `Glossary.md`, `Planned-Features/Smart-Contract-Languages/Overview.md`, `Planned-Features/Smart-Contract-Languages/Recorder-Architecture-Guide.md`
- **Seams:** smart-contract-recorders-core, smart-contract-recorders-chains
- **Notes:** Almost entirely \*.status.org progress logs, not specs: low review value.
- **Files:**
  - `Planned-Features/Smart-Contract-Languages/Cairo-StarkNet.status.org` (20,239)
  - `Planned-Features/Smart-Contract-Languages/Circom.status.org` (19,645)
  - `Planned-Features/Smart-Contract-Languages/Leo-Aleo.status.org` (18,180)
  - `Planned-Features/Smart-Contract-Languages/Miden-VM.md` (4,908)
  - `Planned-Features/Smart-Contract-Languages/Miden-VM.status.org` (19,885)

### smart-contract-recorders-chains

- **Repo:** codetracer-specs
- **Persona / rationale:** Alt-chain VM tooling expert: Cadence/Flow, Aiken/Cardano, PolkaVM, Sway/Fuel, Tolk/TON
- **Tokens:** 94,610 (primer 26,255)
- **Primer:** `Glossary.md`, `Planned-Features/Smart-Contract-Languages/Overview.md`, `Planned-Features/Smart-Contract-Languages/Recorder-Architecture-Guide.md`
- **Seams:** smart-contract-recorders-core, smart-contract-recorders-zk
- **Notes:** Almost entirely \*.status.org progress logs, not specs: low review value.
- **Files:**
  - `Planned-Features/Smart-Contract-Languages/Aiken-Cardano.status.org` (18,034)
  - `Planned-Features/Smart-Contract-Languages/Cadence-Flow.status.org` (22,583)
  - `Planned-Features/Smart-Contract-Languages/PolkaVM.status.org` (18,922)
  - `Planned-Features/Smart-Contract-Languages/Sway-FuelVM.md` (2,077)
  - `Planned-Features/Smart-Contract-Languages/Sway-FuelVM.status.org` (16,519)
  - `Planned-Features/Smart-Contract-Languages/Tolk-TON.status.org` (16,475)

### mcr-core-architecture

- **Repo:** codetracer-specs
- **Persona / rationale:** Systems/record-replay expert (rr/Castor/Pernosco background): MCR overall design, invariants, public APIs, interception levels, advanced capabilities
- **Tokens:** 103,330 (primer 14,463)
- **Primer:** `Glossary.md`, `Recording-Backends/Recording-Backends-Overview.md`, `Recording-Backends/RR.md`
- **Seams:** mcr-memory-and-trace-streams, mcr-subsystem-status, mcr-hooking-design, mcr-determinism-and-addresses, mcr-integration-cli-and-diagnostics, mcr-emulator, ctfs-container-and-event-model
- **Notes:** Existing repomix-mcr recipe globs Multi-Core-Recorder/\*_which now pulls ~2.2M tokens including ~115 landing logs; its pattern must be narrowed to a cluster list. Multi-Core-Recorder.md declares_.status.org as non-normative for interface contracts.
- **Files:**
  - `Recording-Backends/Multi-Core-Recorder/MCR-Advanced-Capabilities.md` (10,245)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Interception-Levels.md` (3,883)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Library-APIs.md` (17,979)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md` (11,740)
  - `Recording-Backends/Multi-Core-Recorder/Multi-Core-Recorder.md` (55,272)
  - `Recording-Backends/Multi-Core-Recorder/Spec-Gaps-Audit.md` (4,211)

### mcr-memory-and-trace-streams

- **Repo:** codetracer-specs
- **Persona / rationale:** Storage/memory-systems expert: page CAS, heap strategy outcomes, chunk dictionaries, portable trace format, CT stream protocol
- **Tokens:** 54,277 (primer 27,087)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`, `Trace-Files/Trace-Files-Overview.md`
- **Seams:** mcr-core-architecture, ctfs-container-and-event-model
- **Notes:** MCR-Event-Log-Stream.md is also in ctfs-container-and-event-model.
- **Files:**
  - `Recording-Backends/Multi-Core-Recorder/MCR-CT-Stream-Protocol.md` (7,715)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Event-Stream-Chunk-Dictionaries.md` (7,369)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Heap-Strategy-Outcomes.md` (14,635)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Memory-Page-CAS.md` (7,999)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Memory-Page-CAS.milestones.org` (3,496)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Portable-Trace-Format.md` (7,991)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Portable-Trace-Milestones.md` (2,595)
  - `Trace-Files/MCR-Event-Log-Stream.md` (2,477)

### mcr-subsystem-status

- **Repo:** codetracer-specs
- **Persona / rationale:** Per-subsystem status ledgers of MCR (not specs): data model, ring buffer, snapshot, sync, tracee runtime, replay engine, controller, OS interposition, checkpoint replay, test matrices, managed runtime
- **Tokens:** 82,407 (primer 21,666)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`
- **Seams:** mcr-core-architecture
- **Notes:** Pure status; useful only to check that "completed" milestones match the spec (methodology lens 2).
- **Files:**
  - `Planned-Work/MCR-Replay-Launch-Protocol.milestones.org` (8,823)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Advanced-Capabilities.status.org` (4,289)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Checkpoint-Replay.status.org` (8,309)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Core-Data-Model.status.org` (4,290)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Managed-Runtime.milestones.org` (8,492)
  - `Recording-Backends/Multi-Core-Recorder/MCR-OS-Interposition.status.org` (7,408)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Recording-Controller.status.org` (4,659)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Replay-Engine.status.org` (5,435)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Ring-Buffer-IPC.status.org` (3,429)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Snapshot-Engine.status.org` (4,365)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Sync-Engine.status.org` (5,383)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Test-Matrix.status.org` (814)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Test-Parity.status.org` (1,241)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Tracee-Runtime.status.org` (5,757)
  - `Recording-Backends/Multi-Core-Recorder/Multi-Core-Recorder.status.org` (9,713)

### mcr-hooking-design

- **Repo:** codetracer-specs
- **Persona / rationale:** OS-internals/binary-instrumentation expert: early-bootstrap hook coverage, hook patterns and writing guide, DBI, atomic instrumentation
- **Tokens:** 50,399 (primer 25,549)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Interception-Levels.md`
- **Seams:** mcr-core-architecture, mcr-hooking-ledgers, mcr-determinism-and-addresses, mcr-windows-native-design
- **Notes:** -
- **Files:**
  - `Planned-Work/MCR-Atomic-Instrumentation.milestones.org` (17,141)
  - `Recording-Backends/Multi-Core-Recorder/MCR-DBI-Experiments.md` (2,488)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Early-Bootstrap-Hook-Coverage.md` (5,732)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Hook-Coverage-Patterns.md` (13,199)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Hook-Writing-Guide.md` (11,839)

### mcr-hooking-ledgers

- **Repo:** codetracer-specs
- **Persona / rationale:** Same persona: hook-coverage ledgers
- **Tokens:** 110,736 (primer 28,857)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Early-Bootstrap-Hook-Coverage.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Hook-Coverage-Patterns.md`
- **Seams:** mcr-hooking-design
- **Notes:** Status ledgers (58K + 52K), not specs.
- **Files:**
  - `Recording-Backends/Multi-Core-Recorder/MCR-Early-Bootstrap-Hook-Coverage.status.md` (58,254)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Multi-Mechanism-Hooking.milestones.org` (52,482)

### mcr-determinism-and-addresses

- **Repo:** codetracer-specs
- **Persona / rationale:** Deterministic-replay expert: bootstrap determinism, kernel-picked addresses, address determinism, Go scheduler
- **Tokens:** 114,664 (primer 21,666)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`
- **Seams:** mcr-core-architecture, mcr-hooking-design, mcr-stage0-design, mcr-omniscient-db-algorithms
- **Notes:** -
- **Files:**
  - `Planned-Work/MCR-Cooperative-Replay-Address-Determinism.milestones.org` (13,452)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Bootstrap-Determinism.md` (32,092)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Compiler-Instrumentation.status.org` (17,033)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Go-Scheduler-Design.md` (7,664)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Kernel-Picked-Addresses.md` (44,423)

### mcr-omniscient-db-algorithms

- **Repo:** codetracer-specs
- **Persona / rationale:** Query/DB-algorithms expert: omniscient DB, last-mile precision, algorithm updates, server-side prep
- **Tokens:** 41,626 (primer 15,347)
- **Primer:** `Glossary.md`, `Trace-Files/Trace-Files-Overview.md`
- **Seams:** ctfs-seek-reader-and-format-evolution, mcr-determinism-and-addresses, mcr-emulator, browser-and-server-side-replay
- **Notes:** Justfile recipe repomix-codetracer-algorithms lists Architecture/RR-Backend-Architecture.md, which does not exist (stale entry).
- **Files:**
  - `Architecture/MCR-Algorithm-Updates.md` (12,195)
  - `Planned-Work/RR-Lazy-Emulator-Omniscient-DB-Design.md` (666)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Last-Mile-Precision.md` (3,184)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Omniscient-DB-Algorithms.md` (19,586)
  - `Recording-Backends/Omniscient-DB-Server-Side-Prep.md` (5,995)

### mcr-stage0-design

- **Repo:** codetracer-specs
- **Persona / rationale:** Stage0 (bootstrap-phase recorder) design expert: single-buffer invariant plan, determinism modes, M2 design, rationale, expansion plan
- **Tokens:** 78,763 (primer 21,666)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`
- **Seams:** mcr-determinism-and-addresses, mcr-stage0-investigations, mcr-stage0-platform-ports
- **Notes:** -
- **Files:**
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Design-Rationale.md` (7,226)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Determinism-Modes-MW88h.md` (14,484)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Expansion-Plan.md` (8,670)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-LoaderWorkerPool-Research-MW88g.md` (9,358)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-M2-Design-SBI24.md` (11,230)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Single-Buffer-Invariant-Plan.md` (27,795)

### mcr-stage0-investigations

- **Repo:** codetracer-specs
- **Persona / rationale:** Allocator/loader-level determinism expert: stage0 allocation audits, dewrap, escaping allocations, thread enumeration, CRT classification (completed-investigation reports)
- **Tokens:** 78,905 (primer 49,461)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Single-Buffer-Invariant-Plan.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`
- **Seams:** mcr-stage0-design, mcr-stage0-platform-ports
- **Notes:** Auto-filled with remaining MCR-Stage0-\* design/audit docs not in other clusters or excluded landing logs (see exclusions filter). Audit-style reports of completed investigations.
- **Files:**
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-CRT-Allocation-Classification.md` (6,899)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Cat-BC-Allocation-Audit.md` (7,560)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Dewrap-Audit-SBI22.md` (8,497)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Dewrap-SBI23a.md` (4,169)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Dewrap-SBI23b.md` (5,188)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Divergence-Writers-SBI17.md` (6,236)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Escaping-Allocations-SBI18c.md` (6,123)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Events-vs-Escapes-SBI18e.md` (5,277)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Msvcrt-Strip-SBI18d.md` (5,161)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Mw85c-Fix-SBI21.md` (6,888)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Nim-Alloc-Audit-SBI15a.md` (6,069)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-SBI26c-Classify-Remediate.md` (6,452)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Threads-Enumeration-SBI18b.md` (4,386)

### mcr-stage0-platform-ports

- **Repo:** codetracer-specs
- **Persona / rationale:** Platform-port expert: Linux and macOS stage0, inject, Go support, macOS replay symmetry
- **Tokens:** 131,114 (primer 21,666)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`
- **Seams:** mcr-core-architecture, mcr-determinism-and-addresses, mcr-android-stk
- **Notes:** Cluster alone 131K but 152K with primer: over budget.
- **Files:**
  - `Planned-Work/MCR-Stage0-Linux.milestones.org` (28,708)
  - `Planned-Work/MCR-Stage0-macOS.milestones.org` (32,243)
  - `Planned-Work/MCR-macOS-Go-Support.milestones.org` (6,000)
  - `Planned-Work/MCR-macOS-Stage0-Inject.milestones.org` (15,822)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Post-Launch-Attach.md` (975)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Linux-Audit.md` (9,735)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-macOS-Audit.md` (12,254)
  - `Recording-Backends/Multi-Core-Recorder/MCR-macOS-Replay-Symmetry-Options.md` (18,527)
  - `Recording-Backends/Multi-Core-Recorder/MCR-macOS-Stage0-Inject.md` (6,850)

### mcr-android-stk

- **Repo:** codetracer-specs
- **Persona / rationale:** Mobile/Android runtime expert: Android Simulation Toolkit design and cooperative mobile recording
- **Tokens:** 68,499 (primer 21,666)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`
- **Seams:** mcr-emulator, mcr-stage0-platform-ports
- **Notes:** MCR-Android-STK.md is 62K tokens, mostly one document.
- **Files:**
  - `Recording-Backends/Multi-Core-Recorder/MCR-Android-STK.md` (62,219)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Cooperative-Mobile.md` (3,398)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Cooperative-Mobile.status.org` (2,882)

### mcr-emulator

- **Repo:** codetracer-specs
- **Persona / rationale:** CPU-emulation/record-replay expert: MCR emulator architecture, emulator extension, frozen-process emulator materialization
- **Tokens:** 119,306 (primer 21,666)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`
- **Seams:** mcr-emulator-target-milestones, mcr-core-architecture, mcr-determinism-and-addresses
- **Notes:** The two MW92-EMU landing docs are exceptions to the landing-log exclusion because they carry the emulator design.
- **Files:**
  - `Planned-Work/MCR-Emulator-Extension.milestones.org` (20,327)
  - `Planned-Work/RR-Frozen-Process-Emulator-Materialization.milestones.org` (18,696)
  - `Planned-Work/RR-Lazy-Emulator-Omniscient-DB-Design.md` (666)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Emulator-Architecture.md` (73,782)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW92-EMU-DESIGN-Landing.md` (4,331)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW92-EMU-MILESTONES-Landing.md` (1,504)

### mcr-emulator-target-milestones

- **Repo:** codetracer-specs
- **Persona / rationale:** Same persona as mcr-emulator: single giant milestones ledger for the emulator target architecture
- **Tokens:** 185,101 (primer 83,708)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Emulator-Architecture.md`
- **Seams:** mcr-emulator
- **Notes:** EXCEEDS 150K (185K tokens) as one file; primer adds 18K+. Split by milestone sections (needs a splitter, not a file-level partition) or skip as a status ledger.
- **Files:**
  - `Planned-Work/MCR-Emulator-Target-Architecture.milestones.org` (185,101)

### mcr-integration-cli-and-diagnostics

- **Repo:** codetracer-specs
- **Persona / rationale:** Tooling/DX expert: MCR CLI, server RPC, debug server, CodeTracer/LLDB integration, debugging and diagnostic guides, race detector
- **Tokens:** 113,565 (primer 21,666)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`
- **Seams:** mcr-core-architecture, value-origin-tracking-spec, native-backend-and-ttd
- **Notes:** MCR-Diagnostic-Guide (30K) is an operational guide rather than a spec.
- **Files:**
  - `Planned-Features/MCR-Race-Detector.md` (2,390)
  - `Planned-Work/MCR-Race-Detector.milestones.org` (10,583)
  - `Recording-Backends/Multi-Core-Recorder/MCR-CLI-Integration.status.org` (4,639)
  - `Recording-Backends/Multi-Core-Recorder/MCR-CLI-Interface.md` (9,489)
  - `Recording-Backends/Multi-Core-Recorder/MCR-CSharp-Tracepoint-Evaluation.md` (1,002)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Calltrace-Design.md` (2,272)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Client-Side-Splitting.md` (2,319)
  - `Recording-Backends/Multi-Core-Recorder/MCR-CodeTracer-Integration.status.org` (1,432)
  - `Recording-Backends/Multi-Core-Recorder/MCR-CodeTracer-Visual-Live-Debug.milestones.org` (8,919)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Debug-Server.status.org` (5,915)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Debugging-Guide.md` (4,748)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Diagnostic-Guide.md` (30,287)
  - `Recording-Backends/Multi-Core-Recorder/MCR-E2E-Integration.status.org` (2,594)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Internals-Debugging-Guide.md` (7,854)
  - `Recording-Backends/Multi-Core-Recorder/MCR-LLDB-Integration.status.org` (2,512)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Live-Debug.status.org` (1,514)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Lustre-Trace-Analysis.md` (2,656)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Parallel-Tracepoint-Collection.md` (2,073)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Server-RPC-Interface.md` (8,628)
  - `Recording-Backends/Multi-Core-Recorder/Nim-Development-Guidelines.md` (1,739)

### mcr-windows-native-design

- **Repo:** codetracer-specs
- **Persona / rationale:** Windows internals expert: inline hooking, internal structs, RR-pattern bootstrap, cascade investigation
- **Tokens:** 98,907 (primer 21,666)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`
- **Seams:** mcr-windows-ctmcr-port-milestones, mcr-windows-clr-integration, mcr-hooking-and-bootstrap
- **Notes:** -
- **Files:**
  - `Planned-Refactorings/Windows-Devenvs-Migration.md` (2,731)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Windows-Cascade-Investigation.milestones.org` (27,120)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Windows-Inline-Hooking.md` (1,362)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Windows-Inline-Hooking.milestones.org` (16,406)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Windows-Internal-Structs.md` (11,309)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Windows-RR-Pattern-Bootstrap-Phase4a.md` (20,292)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Windows-RR-Pattern-Bootstrap.md` (19,687)

### mcr-windows-clr-integration

- **Repo:** codetracer-specs
- **Persona / rationale:** .NET CLR profiling/instrumentation expert
- **Tokens:** 93,891 (primer 21,666)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Recorder-Architecture-Invariants.md`
- **Seams:** mcr-windows-native-design, mcr-windows-clr-recon
- **Notes:** The milestones.org (87K) is a status ledger.
- **Files:**
  - `Recording-Backends/Multi-Core-Recorder/MCR-Windows-CLR-Integration.md` (7,018)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Windows-CLR-Integration.milestones.org` (86,873)

### mcr-windows-clr-recon

- **Repo:** codetracer-specs
- **Persona / rationale:** .NET CLR reconnaissance notes (single file)
- **Tokens:** 72,874 (primer 16,944)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Windows-CLR-Integration.md`
- **Seams:** mcr-windows-clr-integration
- **Notes:** Reconnaissance notes rather than a spec.
- **Files:**
  - `Recording-Backends/Multi-Core-Recorder/MCR-Windows-CLR-Integration.recon.md` (72,874)

### mcr-windows-ctmcr-port-milestones

- **Repo:** codetracer-specs
- **Persona / rationale:** Windows port ledger for ct-mcr (single file)
- **Tokens:** 267,735 (primer 21,235)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Windows-Internal-Structs.md`
- **Seams:** mcr-windows-native-design
- **Notes:** EXCEEDS 150K (268K tokens in ONE file). Status ledger, not a spec; recommend skipping or splitting by milestone section.
- **Files:**
  - `Recording-Backends/Multi-Core-Recorder/MCR-Windows-CtMcr-Port.milestones.org` (267,735)

### mcr-visual-replay

- **Repo:** codetracer-specs
- **Persona / rationale:** Rendering/replay-UX expert: visual (video/frame) replay engine, snapshot tooling, CTFS visual replay streams, GUI visual replay, video session capture
- **Tokens:** 143,046 (primer 15,347)
- **Primer:** `Glossary.md`, `Trace-Files/Trace-Files-Overview.md`
- **Seams:** mcr-visual-replay-engine-validation, ctfs-container-and-event-model, gui-panes-and-layout
- **Notes:** Cluster alone 143K but 158K with primer: over budget.
- **Files:**
  - `GUI/Debugging-Features/Visual-Replay.md` (7,475)
  - `GUI/Debugging-Features/Visual-Replay.milestones.org` (11,582)
  - `Planned-Work/Video-Session-Capture.md` (2,919)
  - `Planned-Work/Video-Session-Capture.milestones.org` (3,176)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Visual-Replay-Snapshot-Tooling.md` (3,155)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Visual-Replay-Snapshot-Tooling.milestones.org` (3,089)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Visual-Replay.md` (21,296)
  - `Recording-Backends/Multi-Core-Recorder/MCR-Visual-Replay.milestones.org` (80,180)
  - `Trace-Files/CTFS-Visual-Replay-Streams.md` (4,080)
  - `Trace-Files/CTFS-Visual-Replay-Streams.milestones.org` (6,094)

### mcr-visual-replay-engine-validation

- **Repo:** codetracer-specs
- **Persona / rationale:** Validation/test-plan expert for the visual replay engine
- **Tokens:** 46,679 (primer 31,222)
- **Primer:** `Glossary.md`, `Recording-Backends/Multi-Core-Recorder/MCR-Visual-Replay.md`
- **Seams:** mcr-visual-replay
- **Notes:** Single milestones ledger (47K); test plan, not a spec. Primer adds 5K.
- **Files:**
  - `Recording-Backends/Multi-Core-Recorder/MCR-Visual-Replay-Engine-Validation.milestones.org` (46,679)

### value-origin-tracking-spec

- **Repo:** codetracer-specs
- **Persona / rationale:** Dataflow/provenance expert: backward value-origin chains across GUI, VS Code, MCP/CLI; cross-process origin
- **Tokens:** 79,256 (primer 9,926)
- **Primer:** `Glossary.md`
- **Seams:** value-origin-tracking-milestones, gui-panes-and-layout, mcr-integration-cli-and-diagnostics
- **Notes:** Campaign is marked complete; Closeout/Closure-Plan/audit docs are retrospective.
- **Files:**
  - `GUI/Debugging-Features/Value-Origin-Tracking.md` (49,265)
  - `GUI/Test-Scenarios/Cross-Process-Origin-E2E-Test-Design.md` (9,662)
  - `Planned-Features/Cross-Tracer-Origin-Test.audit.md` (2,812)
  - `Planned-Features/Value-Origin-Campaign-Closeout.md` (5,340)
  - `Planned-Features/Value-Origin-Closure-Plan.audit.md` (11,778)
  - `Planned-Features/value-origin-ci-scripts/README.md` (399)

### value-origin-tracking-milestones

- **Repo:** codetracer-specs
- **Persona / rationale:** Same persona: the single milestone ledger (M0-M33) for value-origin tracking
- **Tokens:** 130,385 (primer 59,191)
- **Primer:** `Glossary.md`, `GUI/Debugging-Features/Value-Origin-Tracking.md`
- **Seams:** value-origin-tracking-spec
- **Notes:** 130K tokens in one file; with the 49K primer spec it is ~180K total: EXCEEDS 150K when primer included. Status ledger, low spec value.
- **Files:**
  - `Planned-Features/Value-Origin-Tracking.milestones.org` (130,385)

### observability-platform

- **Repo:** codetracer-specs
- **Persona / rationale:** Observability/distributed-tracing and SaaS-architecture expert
- **Tokens:** 146,432 (primer 9,926)
- **Primer:** `Glossary.md`
- **Seams:** ci-platform, trace-files
- **Notes:** Cluster alone 146K but 156K with primer: over budget. 142K: close to the limit. milestones.org (111K) is the bulk. paas-feature-checklist.md is a competitor feature inventory (placed here as best fit, uncertain).
- **Files:**
  - `Observability-Platform/Observability-Platform-Overview.md` (17,077)
  - `Observability-Platform/Observability-Platform.milestones.org` (110,911)
  - `Observability-Platform/docs/attribute-url-contract-v0.md` (1,156)
  - `Observability-Platform/docs/direct-storage-data-path.md` (4,080)
  - `Observability-Platform/docs/e2e-constellation-v0.md` (887)
  - `Observability-Platform/docs/m14-m37-recording-reality-audit.md` (2,665)
  - `Observability-Platform/docs/multi-tenant-incus-deployment.md` (3,008)
  - `Observability-Platform/docs/repo-creation-plan.md` (1,936)
  - `paas-feature-checklist.md` (4,712)

### agent-facing-interfaces

- **Repo:** codetracer-specs
- **Persona / rationale:** Developer-tools/agent-integration expert: DeepReview, MCP server, CLI, agent evaluation
- **Tokens:** 130,405 (primer 9,926)
- **Primer:** `Glossary.md`
- **Seams:** gui-panes-and-layout, value-origin-tracking-spec, ci-platform
- **Notes:** DeepReview/DeepReview.status.org and the _.status.org/_.milestones.org files are trackers.
- **Files:**
  - `Agent-Tooling/Agent-Performance-Evaluations.md` (874)
  - `CLI.md` (3,017)
  - `DeepReview/API-Endpoints-Spec.md` (7,997)
  - `DeepReview/Agentic-Coding-Integration.md` (7,104)
  - `DeepReview/Agentic-Coding-Integration.milestones.org` (18,142)
  - `DeepReview/Browser-Extension-Spec.md` (17,894)
  - `DeepReview/CLI-Reference.md` (5,195)
  - `DeepReview/Data-Collection-Algorithm.md` (12,962)
  - `DeepReview/DeepReview-GUI.md` (2,756)
  - `DeepReview/DeepReview-GUI.milestones.org` (2,189)
  - `DeepReview/DeepReview-Overview.md` (473)
  - `DeepReview/DeepReview.status.org` (11,561)
  - `DeepReview/File-Format-Spec.md` (8,471)
  - `Planned-Features/CodeTracer-MCP-Server.md` (12,809)
  - `Planned-Features/CodeTracer-MCP-Server.status.org` (15,503)
  - `Testing/Agent-Bug-Testing-Guide.md` (3,458)

### ci-platform

- **Repo:** codetracer-specs
- **Persona / rationale:** Cloud/CI platform architect: CodeTracer-CI domain model, message contracts, backends, cluster storage, Nim port, live monitoring
- **Tokens:** 82,504 (primer 9,926)
- **Primer:** `Glossary.md`
- **Seams:** observability-platform, isonim-platform-hosting, browser-and-server-side-replay
- **Notes:** Near the limit; the three \*.milestones.org (87K) are ledgers. Overlaps with codetracer-ci/rewrite-docs and codetracer-ci/docs (not included; out of this repo).
- **Files:**
  - `Architecture/CodeTracer-CI/Backend-Abstractions-Decisions.md` (5,573)
  - `Architecture/CodeTracer-CI/Backend-Abstractions-Risks.md` (4,005)
  - `Architecture/CodeTracer-CI/Cluster-Storage-Decisions.md` (6,481)
  - `Architecture/CodeTracer-CI/Cluster-Storage-Risks.md` (4,197)
  - `Architecture/CodeTracer-CI/Domain-Model.md` (5,293)
  - `Architecture/CodeTracer-CI/Message-Contracts.md` (5,192)
  - `Architecture/CodeTracer-CI/Overview.md` (4,783)
  - `Architecture/CodeTracer-CI/Replay-Flow.md` (7,886)
  - `Architecture/CodeTracer-CI/Testing-Strategy.md` (2,428)
  - `Architecture/Continuous-Server-Recording.milestones.org` (5,072)
  - `Planned-Features/CI-Runs-Live-Monitoring.md` (12,023)
  - `Planned-Features/CI-Runs-Live-Monitoring.status.org` (6,055)
  - `Planned-Work/CI-stabilization-202606.md` (4,481)
  - `Testing/Cross-Repo-CI-Integration.md` (4,722)
  - `Testing/Stripe-Testing-Guide.md` (4,313)

### ci-platform-milestones

- **Repo:** codetracer-specs
- **Persona / rationale:** Same persona: CI platform milestone ledgers (backend abstractions, cluster storage, Nim port)
- **Tokens:** 86,975 (primer 20,002)
- **Primer:** `Glossary.md`, `Architecture/CodeTracer-CI/Overview.md`, `Architecture/CodeTracer-CI/Domain-Model.md`
- **Seams:** ci-platform
- **Notes:** Status ledgers.
- **Files:**
  - `Architecture/CodeTracer-CI/Backend-Abstractions.milestones.org` (38,325)
  - `Architecture/CodeTracer-CI/Cluster-Storage-And-Deployment.milestones.org` (29,450)
  - `Architecture/CodeTracer-CI/Nim-Port.milestones.org` (19,200)

### gui-panes-and-layout

- **Repo:** codetracer-specs
- **Persona / rationale:** Desktop-UX/IDE expert: GUI overview, panes, debugging features, layout, omnibox, shortcuts, build output, HTTP panel, auto-hide, column-aware nav, GUI test scenarios
- **Tokens:** 123,610 (primer 12,650)
- **Primer:** `GUI/GUI-Overview.md`, `Glossary.md`
- **Seams:** viewmodel-architecture, value-origin-tracking-spec, mcr-visual-replay, isonim-core-framework
- **Notes:** Core pane specs are tiny (1-3K each); the bulk is GUI/Test-Scenarios.
- **Files:**
  - `Front-Ends/Electron-GUI.md` (1,700)
  - `Front-Ends/Front-Ends-Overview.md` (1,366)
  - `GUI/Commands-And-Omnibox.md` (2,423)
  - `GUI/Core-Panes/Call-Trace-Pane.md` (2,513)
  - `GUI/Core-Panes/Editor-Pane.md` (2,651)
  - `GUI/Core-Panes/Event-Log-Pane.md` (2,278)
  - `GUI/Core-Panes/Scratchpad-Pane.md` (1,145)
  - `GUI/Core-Panes/VCS-Panel.md` (2,733)
  - `GUI/Core-Panes/Variable-State-Pane.md` (2,407)
  - `GUI/Debugging-Features/Breakpoints-And-Tracepoints.md` (2,093)
  - `GUI/Debugging-Features/Correlation-Markers.md` (8,179)
  - `GUI/Debugging-Features/Debugger-Controls.md` (2,363)
  - `GUI/Debugging-Features/Omniscience-Flow.md` (3,610)
  - `GUI/Debugging-Features/Request-Panel-UX-Contract.md` (379)
  - `GUI/GUI-Overview.md` (2,724)
  - `GUI/Keyboard-Shortcuts-System.md` (2,582)
  - `GUI/Layout-And-Navigation/Layout-System.md` (2,858)
  - `GUI/Multi-Window-Tab-Management.md` (762)
  - `GUI/Test-Scenarios/Cross-Process-Origin-E2E-Test-Design.md` (9,662)
  - `GUI/Test-Scenarios/Live-HCR-GUI-E2E-Test-Design.md` (9,532)
  - `GUI/Test-Scenarios/Test-Scenario-Index.md` (9,350)
  - `GUI/Welcome-And-Sessions/Welcome-Screen.md` (2,311)
  - `Methodologies/visual-design-iteration.md` (2,793)
  - `Planned-Features/Auto-Hide-Panes.md` (9,712)
  - `Planned-Features/Auto-Hide-Panes.status.org` (10,271)
  - `Planned-Features/Build-Output-Pane.md` (3,924)
  - `Planned-Features/Build-Output-Pane.status.org` (11,594)
  - `Planned-Features/External-File-Changes-And-Three-Way-Merge.md` (708)
  - `Planned-Features/HTTP-Request-Panel.md` (3,930)
  - `Planned-Features/HTTP-Request-Panel.milestones.org` (5,057)

### viewmodel-architecture

- **Repo:** codetracer-specs
- **Persona / rationale:** Frontend-architecture expert: ViewModel layer, state mirroring, multi-replay windows, collaborative sessions, component architecture, DAP/protocols
- **Tokens:** 109,043 (primer 12,650)
- **Primer:** `Glossary.md`, `GUI/GUI-Overview.md`
- **Seams:** gui-panes-and-layout, isonim-core-framework, native-backend-and-ttd, ctfs-seek-reader-and-format-evolution
- **Notes:** Multi-Replay-Window-Architecture exists twice (Refactoring-Plans md + Planned-Work milestones); check for drift.
- **Files:**
  - `Architecture/CodeTracer-DAP-Extensions.md` (2,285)
  - `Architecture/Communication-Protocols.md` (2,898)
  - `Architecture/Component-Architecture.md` (13,174)
  - `Architecture/Lustre-Elimination.md` (1,276)
  - `Architecture/ViewModel-State-Mirroring.md` (5,572)
  - `Planned-Features/Collaborative-ViewModel-Sessions-M9-Security.md` (766)
  - `Planned-Features/Collaborative-ViewModel-Sessions.md` (13,764)
  - `Planned-Features/Collaborative-ViewModel-Sessions.milestones.org` (13,629)
  - `Planned-Work/Multi-Replay-Window-Architecture.milestones.org` (10,517)
  - `Refactoring-Plans/Multi-Replay-Window-Architecture.md` (10,437)
  - `Refactoring-Plans/ViewModel-Architecture.md` (20,317)
  - `Testing/DAP-Based-Testing-Architecture.md` (3,136)
  - `Testing/ViewModel-Testing-Architecture.md` (11,272)

### native-backend-and-ttd

- **Repo:** codetracer-specs
- **Persona / rationale:** Debugger-backend expert: native backend architecture, rr/TTD backends, multi-process/thread support, Intel PT research
- **Tokens:** 75,095 (primer 14,463)
- **Primer:** `Glossary.md`, `Recording-Backends/Recording-Backends-Overview.md`, `Recording-Backends/RR.md`
- **Seams:** mcr-core-architecture, viewmodel-architecture, testing-conventions-and-catalogs
- **Notes:** Complemented by codetracer-native-backend/docs/ (see cluster native-backend-repo-docs).
- **Files:**
  - `Architecture/Native-Backend-Architecture.md` (24,545)
  - `Architecture/Native-Backend-Issues-Audit.md` (7,319)
  - `Architecture/Native-Backend-Module-Map.md` (8,174)
  - `Recording-Backends/Intel-PT-Call-Trace-Research.md` (8,573)
  - `Recording-Backends/TTD-Language-Prerequisites.md` (3,351)
  - `Refactoring-Plans/Public-Private-Backend-Split.md` (4,278)
  - `Testing/Multi-Process-Multi-Thread-DAP-Integration-Tests.md` (6,572)
  - `Testing/Multi-Process-Multi-Thread-Support.status.org` (5,108)
  - `Testing/Multi-Process-Multi-Thread-Test-Catalog.md` (7,175)

### testing-conventions-and-catalogs

- **Repo:** codetracer-specs
- **Persona / rationale:** QA/test-architecture expert: testing guidelines, UI/WDIO catalogs, performance targets, GUI test stabilization
- **Tokens:** 87,845 (primer 9,926)
- **Primer:** `Glossary.md`
- **Seams:** test-runners-and-frameworks, viewmodel-architecture
- **Notes:** -
- **Files:**
  - `Planned-Features/CodeTracer-Test-Framework-Research-Template.md` (2,088)
  - `Planned-Features/GUI-Test-Stabilization-2026-05.status.org` (23,235)
  - `Planned-Features/Performance-And-E2E-Coverage.milestones.org` (23,712)
  - `Planned-Work/GuiAssert-Library.md` (3,572)
  - `Testing/Performance-Targets.md` (2,025)
  - `Testing/Test-Co-Location-Convention.md` (1,964)
  - `Testing/Test-Program-Layout.md` (2,194)
  - `Testing/Testing-Guidelines.md` (7,646)
  - `Testing/Testing-Overview.md` (1,901)
  - `Testing/UI-Test-Catalog.md` (8,648)
  - `Testing/UI-Test-Debugging-Guide.md` (2,579)
  - `Testing/UI-Tests-Overview.md` (1,605)
  - `Testing/WDIO-Extension-Test-Catalog.md` (2,514)
  - `Testing/WDIO-Test-Debugging-Guide.md` (4,162)

### test-runners-and-frameworks

- **Repo:** codetracer-specs
- **Persona / rationale:** Test-framework/runner design expert: parallel Nim test framework, incremental test runner, test runner, HCR/streaming validation
- **Tokens:** 144,045 (primer 17,572)
- **Primer:** `Glossary.md`, `Testing/Testing-Guidelines.md`
- **Seams:** testing-conventions-and-catalogs, isonim-core-framework
- **Notes:** Cluster alone 144K but 161K with primer: over budget. Includes hot-code-reloading specs (small) since they are consumed by the test runner; HCR could be its own ~25K cluster.
- **Files:**
  - `GUI/Test-Scenarios/Live-HCR-GUI-E2E-Test-Design.md` (9,532)
  - `Planned-Features/CodeTracer-Test-Runner.milestones.org` (6,340)
  - `Planned-Features/HCR-Streaming-Validation.milestones.org` (5,759)
  - `Planned-Features/Hot-Code-Reloading-High-Level-Interfaces.md` (5,731)
  - `Planned-Features/Incremental-Test-Runner.milestones.org` (42,833)
  - `Planned-Features/Nim-Parallel-Test-Framework-Proposals.md` (11,999)
  - `Planned-Features/Nim-Parallel-Test-Framework.md` (52,729)
  - `Planned-Features/Reprobuild-HCR-MCR-DAP.milestones.org` (2,314)
  - `Planned-Features/Reprobuild-Hot-Code-Reloading.md` (675)
  - `Planned-Features/Streaming-Recording-And-HCR-Testing.milestones.org` (5,601)
  - `Planned-Features/hcr-validation-tests/python/README.md` (532)

### launcher-packaging-and-licensing

- **Repo:** codetracer-specs
- **Persona / rationale:** Distribution/packaging expert: launcher, recorder packaging runbooks, EULA, path/runtime-path strategy
- **Tokens:** 122,490 (primer 9,926)
- **Primer:** `Glossary.md`
- **Seams:** ci-platform, trace-filters-and-recorder-conventions
- **Notes:** runbooks/packaging/\* are 21 near-identical templated runbooks (~43K tokens): low review value. Launcher.status.org (38K) is a ledger.
- **Files:**
  - `Architecture/Build-Outputs-And-Path-Resolution.md` (3,316)
  - `Architecture/Path-Handling-Strategy.md` (2,858)
  - `Architecture/Path-Handling-Strategy.status.org` (2,204)
  - `Architecture/Runtime-Paths-Strategy.md` (6,013)
  - `Planned-Features/CodeTracer-End-User-Licensing.md` (10,208)
  - `Planned-Features/CodeTracer-Launcher.md` (15,677)
  - `Planned-Work/CodeTracer-Launcher.status.org` (38,526)
  - `runbooks/README.md` (631)
  - `runbooks/packaging/_template.md` (1,192)
  - `runbooks/packaging/codetracer-beam-recorder.md` (1,141)
  - `runbooks/packaging/codetracer-cairo-recorder.md` (2,200)
  - `runbooks/packaging/codetracer-cardano-recorder.md` (2,213)
  - `runbooks/packaging/codetracer-circom-recorder.md` (2,205)
  - `runbooks/packaging/codetracer-evm-recorder.md` (2,193)
  - `runbooks/packaging/codetracer-flow-recorder.md` (2,193)
  - `runbooks/packaging/codetracer-fuel-recorder.md` (2,193)
  - `runbooks/packaging/codetracer-js-recorder.md` (1,133)
  - `runbooks/packaging/codetracer-launcher.md` (3,116)
  - `runbooks/packaging/codetracer-leo-recorder.md` (2,190)
  - `runbooks/packaging/codetracer-miden-recorder.md` (2,200)
  - `runbooks/packaging/codetracer-move-recorder.md` (2,196)
  - `runbooks/packaging/codetracer-native-recorder.md` (2,206)
  - `runbooks/packaging/codetracer-php-recorder.md` (1,163)
  - `runbooks/packaging/codetracer-polkavm-recorder.md` (2,210)
  - `runbooks/packaging/codetracer-python-recorder.md` (1,145)
  - `runbooks/packaging/codetracer-ruby-recorder.md` (1,161)
  - `runbooks/packaging/codetracer-solana-recorder.md` (2,204)
  - `runbooks/packaging/codetracer-ton-recorder.md` (2,189)
  - `runbooks/packaging/codetracer-wasm-recorder.md` (2,206)
  - `runbooks/packaging/codetracer-wasmi-recorder.md` (2,208)

### browser-and-server-side-replay

- **Repo:** codetracer-specs
- **Persona / rationale:** Web/WASM replay-architecture expert: browser replay, unified architecture
- **Tokens:** 43,594 (primer 15,347)
- **Primer:** `Glossary.md`, `Trace-Files/Trace-Files-Overview.md`
- **Seams:** ctfs-seek-reader-and-format-evolution, observability-platform, isonim-core-framework
- **Notes:** Small (~40K tokens); could merge into ctfs-seek-reader-and-format-evolution.
- **Files:**
  - `Planned-Work/Browser-Based-Replaying.md` (9,602)
  - `Planned-Work/Browser-Replay.status.org` (19,684)
  - `Planned-Work/Unified-Browser-Replay-Architecture.md` (6,508)
  - `Recording-Backends/Omniscient-DB-Server-Side-Prep.md` (5,995)
  - `Trace-Files/Storage-Query-Protocol.md` (1,805)

### repo-conventions-and-refactors

- **Repo:** codetracer-specs
- **Persona / rationale:** Maintainer expert: naming, recording-identifier migration, logging, information-leak cleanup
- **Tokens:** 56,981 (primer 9,926)
- **Primer:** `Glossary.md`
- **Seams:** ctfs-container-and-event-model, mcr-integration-cli-and-diagnostics
- **Notes:** Mostly refactor plans and status; Recording-Identifier-Migration.status.org (36K) is a ledger.
- **Files:**
  - `Architecture/Logging-Guidelines.md` (1,590)
  - `Planned-Work/Cleanup-Information-Leaks.md` (3,381)
  - `Planned-Work/Logging-Audit.md` (3,206)
  - `Refactoring-Plans/Naming-Alignment.md` (6,729)
  - `Refactoring-Plans/Naming-Alignment.status.org` (688)
  - `Refactoring-Plans/Recording-Identifier-Migration.md` (4,936)
  - `Refactoring-Plans/Recording-Identifier-Migration.status.org` (36,451)

### nim-toolchain-and-patches

- **Repo:** codetracer-specs
- **Persona / rationale:** Nim-compiler expert: compiler fork patches and version policy
- **Tokens:** 56,066 (primer 9,926)
- **Primer:** `Glossary.md`
- **Seams:** trace-filters-and-recorder-conventions
- **Notes:** Nim-Compiler-Patches.md is 50K tokens in one file.
- **Files:**
  - `Nim-Compiler-Patches.md` (50,326)
  - `Nim-Versions-Used-By-CodeTracer.md` (4,979)
  - `Planned-Work/Nim-Stew-SlimSystem-Upstream.md` (761)

### isonim-core-framework

- **Repo:** codetracer-specs
- **Persona / rationale:** UI-framework expert: IsoNim isomorphic Nim UI framework, cross-platform backends, hot module reload, nim-everywhere facades
- **Tokens:** 118,070 (primer 11,292)
- **Primer:** `Front-Ends/Front-Ends-Overview.md`, `Glossary.md`
- **Seams:** isonim-editor-spec, isonim-tui, isonim-render-stream, viewmodel-architecture
- **Notes:** -
- **Files:**
  - `Front-Ends/IsoNim/Async-Demo-Story.md` (2,846)
  - `Front-Ends/IsoNim/Async-Demo-Story.milestones.org` (11,486)
  - `Front-Ends/IsoNim/Hot-Module-Reload-Host-Interop.md` (3,063)
  - `Front-Ends/IsoNim/Hot-Module-Reload-Native.md` (5,456)
  - `Front-Ends/IsoNim/Hot-Module-Reload-Native.milestones.org` (4,294)
  - `Front-Ends/IsoNim/Hot-Module-Reload.md` (7,724)
  - `Front-Ends/IsoNim/Hot-Module-Reload.milestones.org` (4,850)
  - `Front-Ends/IsoNim/IsoNim.md` (8,972)
  - `Front-Ends/IsoNim/IsoNim.status.org` (7,999)
  - `Front-Ends/IsoNim/Zero-Copy-HTTP-Handlers.milestones.org` (3,054)
  - `Front-Ends/IsoNim/isonim-android.status.md` (4,248)
  - `Front-Ends/IsoNim/isonim-cocoa.status.md` (9,110)
  - `Front-Ends/IsoNim/isonim-competitive-landscape.md` (4,609)
  - `Front-Ends/IsoNim/isonim-component-layer.md` (2,132)
  - `Front-Ends/IsoNim/isonim-cross-platform-architecture.md` (4,879)
  - `Front-Ends/IsoNim/isonim-freya.status.md` (1,151)
  - `Front-Ends/IsoNim/isonim-gpui.status.md` (1,025)
  - `Front-Ends/IsoNim/isonim-routing-server-functions.status.md` (4,379)
  - `Front-Ends/IsoNim/isonim-tailwind.md` (2,641)
  - `Front-Ends/IsoNim/isonim-test-review.status.md` (2,817)
  - `Front-Ends/IsoNim/isonim-viewmodel-testing.md` (3,175)
  - `Front-Ends/IsoNim/nim-everywhere-Async-Fork.md` (6,152)
  - `Front-Ends/IsoNim/nim-everywhere-Time-Facade.md` (3,060)
  - `Front-Ends/IsoNim/nim-everywhere-Time-Facade.milestones.org` (8,948)

### isonim-editor-spec

- **Repo:** codetracer-specs
- **Persona / rationale:** Code-editor/web-perf expert: IsoNim editor component spec and its polish/perf/transport milestone sets
- **Tokens:** 144,058 (primer 18,898)
- **Primer:** `Front-Ends/IsoNim/IsoNim.md`, `Glossary.md`
- **Seams:** isonim-editor-status, isonim-core-framework, isonim-render-stream
- **Notes:** Cluster alone 144K but 162K with primer: over budget. Editor-\* milestone files (~80K) are mostly milestone ledgers; isonim-editor.md alone is 54K.
- **Files:**
  - `Front-Ends/IsoNim/Editor-Chrome-Polish.milestones.org` (23,656)
  - `Front-Ends/IsoNim/Editor-Click-Cadence.milestones.org` (1,875)
  - `Front-Ends/IsoNim/Editor-Element-Tree-Streaming.milestones.org` (7,729)
  - `Front-Ends/IsoNim/Editor-Followup-Hardening.milestones.org` (3,415)
  - `Front-Ends/IsoNim/Editor-Lossless-Transport-2.milestones.org` (4,654)
  - `Front-Ends/IsoNim/Editor-Lossless-Transport.milestones.org` (7,355)
  - `Front-Ends/IsoNim/Editor-Matrix-Closer-2.milestones.org` (2,269)
  - `Front-Ends/IsoNim/Editor-Matrix-Closer.milestones.org` (2,096)
  - `Front-Ends/IsoNim/Editor-Preview-Performance-2.milestones.org` (3,784)
  - `Front-Ends/IsoNim/Editor-Preview-Performance.milestones.org` (13,884)
  - `Front-Ends/IsoNim/Editor-Topbar-Spec.milestones.org` (19,528)
  - `Front-Ends/IsoNim/isonim-editor.md` (53,813)

### isonim-editor-status

- **Repo:** codetracer-specs
- **Persona / rationale:** Same persona: editor progress ledger (single 90K file)
- **Tokens:** 89,519 (primer 53,813)
- **Primer:** `Front-Ends/IsoNim/isonim-editor.md`
- **Seams:** isonim-editor-spec
- **Notes:** Status log, not a spec; primer adds 54K (~144K total).
- **Files:**
  - `Front-Ends/IsoNim/isonim-editor.status.org` (89,519)

### isonim-render-stream

- **Repo:** codetracer-specs
- **Persona / rationale:** Streaming-rendering/protocol expert: render-stream status ledger and viewport resize streaming
- **Tokens:** 110,333 (primer 18,898)
- **Primer:** `Front-Ends/IsoNim/IsoNim.md`, `Glossary.md`
- **Seams:** isonim-editor-spec, isonim-core-framework
- **Notes:** There is NO standalone render-stream spec: the 103K status ledger is the only document; flag as spec gap. Status, not a spec.
- **Files:**
  - `Front-Ends/IsoNim/Viewport-Resize-Streaming.milestones.org` (7,248)
  - `Front-Ends/IsoNim/isonim-render-stream.status.org` (103,085)

### isonim-tui

- **Repo:** codetracer-specs
- **Persona / rationale:** Terminal-UI expert
- **Tokens:** 89,291 (primer 18,898)
- **Primer:** `Front-Ends/IsoNim/IsoNim.md`, `Glossary.md`
- **Seams:** isonim-core-framework
- **Notes:** milestones.org is 75K ledger.
- **Files:**
  - `Front-Ends/IsoNim/isonim-tui-demo-modernization.status.org` (6,266)
  - `Front-Ends/IsoNim/isonim-tui.md` (8,232)
  - `Front-Ends/IsoNim/isonim-tui.milestones.org` (74,793)

### isonim-platform-hosting

- **Repo:** codetracer-specs
- **Persona / rationale:** PaaS/hosting/billing expert: IsoNim hosting platform, nginx, billing/metering, multi-tenancy, nix infra, website platform
- **Tokens:** 80,903 (primer 14,638)
- **Primer:** `Glossary.md`, `paas-feature-checklist.md`
- **Seams:** ci-platform, observability-platform
- **Notes:** All \*.status ledgers; potential overlap with platform/ repo specs (Metacraft billing/multi-tenancy) outside this scope.
- **Files:**
  - `Front-Ends/IsoNim/isonim-hosting-platform.status.org` (6,367)
  - `Front-Ends/IsoNim/isonim-nginx-caching.status.md` (2,940)
  - `Front-Ends/IsoNim/isonim-nginx.status.md` (7,165)
  - `Front-Ends/IsoNim/isonim-platform-billing-e2e.status.org` (4,559)
  - `Front-Ends/IsoNim/isonim-platform-billing-metering.status.org` (5,142)
  - `Front-Ends/IsoNim/isonim-platform-integration-tests.status.org` (6,434)
  - `Front-Ends/IsoNim/isonim-platform-multi-tenancy.status.org` (7,962)
  - `Front-Ends/IsoNim/isonim-platform-nix-infrastructure.status.org` (11,577)
  - `Front-Ends/IsoNim/isonim-platform-paas-parity.status.org` (12,523)
  - `Front-Ends/IsoNim/isonim-website-platform.status.org` (7,216)
  - `Front-Ends/IsoNim/isonim-website-rewrite.status.org` (4,157)
  - `Front-Ends/IsoNim/metacraft-billing-service.status.org` (4,861)

### isonim-design-review-database

- **Repo:** codetracer-specs
- **Persona / rationale:** Meta: design-review process database (milestones file)
- **Tokens:** 46,670 (primer 9,926)
- **Primer:** `Glossary.md`
- **Seams:** isonim-core-framework
- **Notes:** Single 47K ledger tied to review process; not a spec subsystem. Low priority/skip.
- **Files:**
  - `Front-Ends/IsoNim/Design-Review-Database.milestones.org` (46,670)

### native-backend-repo-docs

- **Repo:** codetracer-native-backend
- **Persona / rationale:** Debugger-backend expert: value loading/rendering, TTD, natvis, rr/TTD shared domain model (spec-like docs in codetracer-native-backend/docs)
- **Tokens:** 86,807 (primer 0)
- **Primer:** none
- **Seams:** native-backend-and-ttd, gui-panes-and-layout
- **Notes:** Separate repo codetracer-native-backend; .status.org ledgers (~120K) are excluded here.
- **Files:**
  - `docs/rr-ttd-shared-domain-model.md`
  - `docs/natvis-integration-design.md`
  - `docs/natvis-development-milestones.md`
  - `docs/ttd-tracepoint-emulation-spec.md`
  - `docs/ttd-capability-matrix.md`
  - `docs/ttd-backend-contract-env.md`
  - `docs/ttd-integration-mapping.md`
  - `docs/windows-ttd-roadmap.md`
  - `docs/delve-integration-research.md`
  - `docs/cross-repo-testing.md`
  - `docs/value-loader-architecture.md`
  - `docs/value-rendering-frontend-guide.md`
  - `docs/value-handling-c-cpp.md`
  - `docs/value-handling-cross-language-analysis.md`
  - `docs/value-handling-implementation-guidelines.md`
  - `docs/value-handling-nim.md`
  - `docs/value-handling-pascal.md`
  - `docs/value-handling-rust.md`

## Not clustered

### Excluded: MCR-Stage0 landing / diagnosis logs (115 files, 621K tokens)

Pattern: `Recording-Backends/Multi-Core-Recorder/` + (`*Landing*.md` | `*Diagnosis*.md` | `MW89-*.md` | `*Bisect*.md`), except the two MW92-EMU landing docs which are in mcr-emulator. Reason: per-landing work diaries (SBI*, MW88*, MW91*, MW89*); implementation history, not reviewable design. If desired, a single "what do these landings tell us the spec got wrong" mining pass could be run separately.

- `Recording-Backends/Multi-Core-Recorder/MCR-Cascade-Investigation-Milestones-Backfill-Landing.md` (2,241)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88b-Landing.md` (4,955)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88c-Landing.md` (7,574)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88d-Landing.md` (5,072)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88e-Landing.md` (6,133)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88f-Landing.md` (4,880)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88g-Landing.md` (5,004)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88h-Mode3-Landing.md` (5,281)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88i-Landing.md` (4,754)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88j-Landing.md` (4,272)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88k-Landing.md` (4,066)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88l-Landing.md` (4,664)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88m-Landing.md` (5,121)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88n-Landing.md` (5,140)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88o-Landing.md` (4,936)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88p-Landing.md` (5,356)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88q-Landing.md` (7,686)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88r-A-Landing.md` (5,943)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88r-B-Landing.md` (6,460)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88r-C-3-Landing.md` (5,403)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88r-C-Landing.md` (5,393)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88r-D-Landing.md` (6,543)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88r-D-followup-A-Landing.md` (5,680)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88r-D-followup-B-Landing.md` (5,059)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW88r-D-followup-C-Landing.md` (5,757)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW90-Landing.md` (5,609)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-AUDIT-Landing.md` (7,509)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-BATCH-2-Landing.md` (3,605)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-BATCH-3-Landing.md` (3,671)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-BATCH-4-Landing.md` (4,043)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-BATCH-5-Landing.md` (4,064)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-BATCH-6-Landing.md` (4,276)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-BATCH-7-Landing.md` (4,518)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-BATCH-8-Landing.md` (3,561)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-DIAG-SEQ-Landing.md` (7,240)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-DOC-KPV-2-Landing.md` (3,848)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-E-Landing.md` (3,241)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-G-Landing.md` (5,075)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-H-Landing.md` (4,872)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-I-Landing.md` (4,971)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-IMPL-5a-Landing.md` (7,310)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-IMPL-5b-2-Landing.md` (9,428)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-IMPL-5b-2D-Landing.md` (10,829)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-IMPL-5b-Landing.md` (7,180)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-IMPL-5c-Landing.md` (6,110)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-INFRA-Landing.md` (3,033)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-10-Landing.md` (5,350)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-11-Landing.md` (6,267)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-12-Landing.md` (6,072)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-13-Landing.md` (6,449)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-14-Landing.md` (6,357)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-15-Landing.md` (3,986)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-16-Landing.md` (6,287)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-17-Landing.md` (4,174)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-18-F1-Landing.md` (4,756)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-18-Landing.md` (6,211)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-19-Landing.md` (3,453)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-2-Landing.md` (2,885)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-20-Landing.md` (5,710)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-21-Landing.md` (5,098)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-22-Landing.md` (5,990)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-23-Landing.md` (6,481)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-24-Landing.md` (7,310)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-25-Landing.md` (5,795)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-26-Landing.md` (5,989)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-27-Landing.md` (5,858)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-28-A-Landing.md` (5,804)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-28-B-Landing.md` (6,857)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-29-Landing.md` (7,503)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-3-Landing.md` (3,505)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-30-Landing.md` (6,065)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-31-AUDIT-Landing.md` (6,755)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-31-B-Safe-Landing.md` (6,370)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-31-Landing.md` (6,058)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-4-Landing.md` (3,461)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-5-Landing.md` (3,978)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-6-Landing.md` (4,047)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-7-Landing.md` (4,765)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-8-Landing.md` (5,024)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-9-Landing.md` (5,021)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-Landing.md` (4,377)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-followup-2-Landing.md` (4,693)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-followup-3-Landing.md` (4,551)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-followup-4-Landing.md` (5,781)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-J-followup-Landing.md` (5,132)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-K-Landing.md` (4,378)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-N-BATCH-Landing.md` (2,135)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-N-BATCH-fix-Landing.md` (4,041)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-PARTIAL-CLEAN-Landing.md` (4,579)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-PARTIAL-FINAL-Landing.md` (5,050)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-RES-5b-Landing.md` (3,455)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-RES-ALL-Landing.md` (3,186)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-RES-FRAG-Landing.md` (4,127)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-RES-PsAttr-Landing.md` (3,855)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-MW91-SBI25b-Landing.md` (3,852)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Mw85c-Diagnosis-SBI20.md` (6,994)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-Residual-Bisect-SBI13.md` (6,237)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-SBI25a-Landing.md` (4,518)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-SBI25b-Landing.md` (6,086)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-SBI25c-Landing.md` (6,176)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-SBI25d-Landing.md` (6,952)
- `Recording-Backends/Multi-Core-Recorder/MCR-Stage0-SBI25e-Landing.md` (5,090)
- `Recording-Backends/Multi-Core-Recorder/MW89-Phase7-Residual-Bisect.md` (2,633)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-NextLayer-E-Diagnosis-v3.md` (7,317)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-NextLayer-E-Diff-Analysis.md` (6,420)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-NextLayer-E-Phase4-Diagnosis.md` (6,165)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-NextLayer-E-Phase6-Diagnosis.md` (4,546)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-NextLayer-E-Phase7-Diagnosis.md` (6,858)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-NextLayer-E-Phase8-MemoryBisect.md` (5,527)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-NextLayer-E-Phase9-PrecisionBisect.md` (4,706)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-NextLayer-EF-Diagnosis.md` (8,445)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-NextLayer-EH-Diagnosis.md` (8,885)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-geid3073-Diagnosis.md` (7,210)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-geid3076-Diagnosis.md` (7,427)
- `Recording-Backends/Multi-Core-Recorder/MW89-Stage0-geid3076-RootCause-Diagnosis.md` (7,004)

### Other unclustered files

| File                                                | Tokens | Reason                                                                                      |
| --------------------------------------------------- | -----: | ------------------------------------------------------------------------------------------- |
| `Documentation-Conventions.md`                      |  1,488 | process doc                                                                                 |
| `Glossary.md`                                       |  9,926 | used as primer in nearly every cluster                                                      |
| `Repo-Requirements.md`                              |  7,962 | process doc                                                                                 |
| `Pxor-Bugs.milestones.org`                          |  1,067 | bug tracker (1K), not a spec                                                                |
| `Working-with-the-CodeTracer-Repos.md`              |  6,757 | process/onboarding doc                                                                      |
| `AGENTS.md`                                         |    175 | agent instructions                                                                          |
| `mw_emb5n12_trace.txt`                              | 34,492 | STRAY debug trace dump committed at repo root (34K tokens); should be deleted from the repo |
| `CLAUDE.md`                                         |    175 | agent instructions                                                                          |
| `Trace-Files/Trace-Files-Overview.md`               |  5,421 | used as primer                                                                              |
| `Planned-Work/MCR-Repo-History-Cleanup.md`          |  2,890 | repo-maintenance note                                                                       |
| `Recording-Backends/RR.md`                          |  1,731 | used as primer                                                                              |
| `Recording-Backends/Recording-Backends-Overview.md` |  2,806 | used as primer                                                                              |

## Stale / superseded / non-spec flags

- `Recording-Backends/Multi-Core-Recorder/MCR-Early-Bootstrap-Hook-Coverage.status.md` (58K), `MCR-Windows-CtMcr-Port.milestones.org` (268K), `MCR-Emulator-Target-Architecture.milestones.org` (185K), `Value-Origin-Tracking.milestones.org` (130K), `Observability-Platform.milestones.org` (111K), `isonim-render-stream.status.org` (103K), `isonim-editor.status.org` (90K): ledgers.
- `Planned-Work/CI-stabilization-202606.md`, `Planned-Features/GUI-Test-Stabilization-2026-05.status.org`: dated stabilization status.
- `Trace-Files/Candidate-*.md`, `Design-Exploration-Holistic.md`: historical format candidates (decision already made; CTFS adopted).
- `Planned-Work/Legacy-CTFS-Format-Cleanup.md`, `Planned-Features/Value-Origin-Campaign-Closeout.md`, `Value-Origin-Closure-Plan.audit.md`: retrospective.
- `Multi-Replay-Window-Architecture` exists in both Refactoring-Plans (md) and Planned-Work (milestones): possible drift.
- `runbooks/packaging/*` (21 near-identical templated files, ~43K): low review value (in launcher-packaging-and-licensing).
- `Recording-Backends/Trace-Filters.md` defers to codetracer-trace-format-spec/Trace-Filters.md as canonical: keep both together.
- Smart-contract `*.status.org` files (~270K total) are progress logs.

## Other codetracer-\* repos (quick look, not clustered except one)

- **codetracer-native-backend/docs**: spec-like docs included as cluster native-backend-repo-docs (18 files, ~87K): TTD, natvis, value-handling, rr/TTD shared domain model. Its `*.status.org` ledgers (TTD 25K, TTD-Tracepoint-Emulation 27K, multi-process-debugging 26K, delve 15K, cross-language 12.5K, runtime-types 11.6K) and `legacy/docs` are excluded (status/legacy).
- **codetracer-ci/docs, rewrite-docs, resources/docs** (~88 md files): deployment guides, ADRs, replay-share-links PRD/test notes. Operational and overlapping with `Architecture/CodeTracer-CI/` in specs. Not clustered; if wanted, add rewrite-docs/ (domain model, postgres schema, target architecture, ~25K) as a seam bundle to ci-platform.
- **codetracer-python-recorder/design-docs** (64 files): 17 ADRs plus implementation plans/status; small per-file. A possible ~60K cluster (ADRs + design-001 + US0028) if a Python-recorder review is wanted. Not clustered.
- **codetracer/docs** (25 small notes, mostly scratch: a.md, small_notes.md, todo_coroutines.md): stale scratch notes, not specs. `windows-dap-transport-adr.md` (1.7K) is the only ADR.
- **codetracer-trace-format/docs** (trace_binary_spec.md 0.4K, trace_json_spec.md 2.2K): legacy; superseded by codetracer-trace-format-spec (flag as stale, check for contradictions).
- codetracer-native-recorder/docs (m49 notes), codetracer-launcher/docs (packaging, publishing), codetracer-browser-extension/docs (api, privacy, terms), codetracer-js-recorder/docs/origin-instrumentation.md, codetracer-wasmi-recorder/docs/usage.md: tiny; could be attached as seam files to the related clusters (launcher-packaging-and-licensing, agent-facing-interfaces, trace-filters-and-recorder-conventions).
- Other recorder repos (cairo, evm, solana, ...) have no spec/design/docs dirs by the quick find.
