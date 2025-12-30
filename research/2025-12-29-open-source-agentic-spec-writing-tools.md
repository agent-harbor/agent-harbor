<!-- cspell:ignore adr-tools browsable daveshanley log4brains npryce OpenAPI stoplightio terrastruct thomvaill vacuum -->

# Open-Source / Free Tools for Agentic Spec Writing — Agent Harbor Integration Notes

Date: 2025-12-29

This memo was split from `research/2025-12-29-open-source-agentic-review-spec-test-tools.md:1` to keep spec-writing tooling separate from PR review and test tooling.

## Spec Writing (docs-as-code, ADRs, and spec linting)

Agentic coding goes off the rails when “what to build” is under-specified. The best spec tooling is:

- easy to run locally
- produces durable artifacts
- enforces consistency without huge ceremony

### 1) ADR tooling (durable decision memory)

| Tool                                | License    | What it does                         | Why it’s good for AH                                                                           |
| ----------------------------------- | ---------- | ------------------------------------ | ---------------------------------------------------------------------------------------------- |
| adr-tools (`npryce/adr-tools`)      | GPL-3.0    | CLI for creating/managing ADRs       | Lightweight “decision ledger” that survives compaction and lets agents/humans anchor tradeoffs |
| log4brains (`thomvaill/log4brains`) | Apache-2.0 | CLI + static site generator for ADRs | Turns ADRs into a browsable site; fits AH’s “artifacts as product surface” direction           |

**Inspected commits:**

- `npryce/adr-tools` @ `b3279baf9be2207d1a4f4bbd608fd0b591c72aee`
- `thomvaill/log4brains` @ `17e32021a8c5130386f17e921d4efa6da7709a66`

### 2) Prose linting (spec quality gates)

| Tool                    | License | Interface + outputs                                              | Why it’s high leverage                                                                          |
| ----------------------- | ------- | ---------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| Vale (`errata-ai/vale`) | MIT     | CLI; supports markup including **Org**; supports `--output=JSON` | Enforces consistent, readable specs and status files; reduces “spec drift” in long-horizon work |

**Inspected commit:** `errata-ai/vale` @ `002dbf73269b063a722d7626e36f0d4088af146b`.

### 3) API spec linting (OpenAPI governance)

| Tool                              | License    | What it does                                                | Why it matters                                                                                    |
| --------------------------------- | ---------- | ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| Spectral (`stoplightio/spectral`) | Apache-2.0 | OpenAPI/AsyncAPI/JSON-schema linter with rulesets           | Industry standard rules engine; good baseline for “spec is executable” approach                   |
| Vacuum (`daveshanley/vacuum`)     | MIT        | OpenAPI linter + dashboard + **change detection** filtering | Great for reducing noise by linting “just what changed”; supports Spectral-compatible annotations |

**Inspected/observed commits:**

- `daveshanley/vacuum` @ `94f35eb6fc8fd280387e1369ea4e63e5cf9a373c`
- `stoplightio/spectral` @ `ae9c5c4020b5f20bb8174bd9b0852f4292865a35`

### 4) Specs as data: validation and diagrams

| Tool                  | License    | What it does                                                   | Why it matters                                                            |
| --------------------- | ---------- | -------------------------------------------------------------- | ------------------------------------------------------------------------- |
| CUE (`cue-lang/cue`)  | Apache-2.0 | Constraint language for JSON/YAML; validate + generate configs | Helpful for “spec → config → tests” workflows and reducing schema drift   |
| D2 (`terrastruct/d2`) | MPL-2.0    | Text-to-diagram language (CLI/library)                         | Keeps architecture diagrams close to specs; improves review comprehension |

## Practical shortlist (spec writing)

1. **vale**: make “spec quality” a gate with JSON output.
2. **adr-tools / log4brains**: make decisions durable and reviewable.
3. **vacuum / spectral**: treat OpenAPI as executable spec and lint only what changed.
