<!-- cspell:ignore actionlint aquasecurity ast-grep browsable CodeQL cyclonedx dandavison daveshanley difftastic footguns gitleaks log4brains nextest npryce OpenAPI qodo reviewdog SARIF Schemathesis semgrep sourcefrog stoplightio terrastruct Testcontainers textlint thomvaill Trivy typos udeps vale vacuum -->

# Open-Source / Free Tools for Agentic Code Review, Spec Writing, and Test Writing — Agent Harbor Integration Notes

Date: 2025-12-29

## Scope

This memo surveys **open-source** (or “free to use locally”) tools that help build an **agentic coding loop** where:

- Work is driven by a harness (plans, milestones, checklists)
- **Verification artifacts** (tests/lints/scans) are the trust signal
- Tool outputs are stored **outside** the model context (files + indexes)
- Review is treated as a **first-class stage** (diff triage + evidence)

It is written specifically for **Agent Harbor** (sandbox + snapshots/time-travel + long-horizon orchestration + review agents).

This is not legal advice; licenses are provided as a practical integration signal.

## Agent Harbor Integration Lens (what “easy” means)

Agent Harbor is already oriented around:

- **Sandboxed execution** for long-running work
- **Snapshot/time-travel** for non-destructive steering
- **Auditability** (command tracing, logs, artifacts)
- **Milestone-based review agents** (`specs/Public/Code-Review-Agents/*`)

So the best “easy integrate” tools are:

1. **CLI-first** (works in sandbox + Nix dev shells)
2. **Machine-readable output** (JSON/SARIF/JUnit) for review agents + UI
3. **Diff-aware or diff-filterable** to reduce noise (reviewdog, “change detection”)
4. **Deterministic** (repeatable outputs) to support time-travel + replay

## Recommended Integration Pattern (for most tools)

**Pattern: “Verifier Pack” → “Review Packet”**

1. Run a curated set of tools (per language / repo type) inside the task workspace.
2. Store raw outputs under something like `.ah/artifacts/<tool>/<run-id>/…`.
3. Generate a compact index (JSON) describing:
   - command + exit code
   - paths to raw logs
   - summary counts (errors/warnings)
   - stable anchors (file:line:col)
4. Feed only the compact index + selected excerpts into review agents.
5. Optionally use a “review plumbing” layer (e.g., reviewdog) to:
   - filter findings to the diff
   - convert formats (SARIF)
   - post PR comments when running in GitHub/GitLab CI

This aligns with the “verifiers become the product” frontier theme captured in `research/2025-12-29-agentic-coding-frontier-synthesis.md`.

---

## Agentic Code Review (LLM review + deterministic review primitives)

### 1) LLM PR review bots (useful as reference implementations)

These are not strictly required for Agent Harbor (AH already has review-agent specs), but they’re useful for:

- how to package diffs + context
- how to write review rubrics
- how to integrate with Git hosting

| Tool                                           | License                            | What it is                          | Why it matters for AH                                                                                       | Integration difficulty                  |
| ---------------------------------------------- | ---------------------------------- | ----------------------------------- | ----------------------------------------------------------------------------------------------------------- | --------------------------------------- |
| PR-Agent (`qodo-ai/pr-agent`)                  | AGPL-3.0                           | LLM-based PR review bot             | Reference for PR-comment workflows + review prompt structure; repo is marked “legacy” but still instructive | Medium (needs Git hosting wiring)       |
| PR Review Agent (`Automattic/pr-review-agent`) | License unclear (no LICENSE found) | Cursor/MCP-based PR review workflow | Shows MCP-driven Git/GitHub operations + a “review macro” (`@@review`)                                      | Not recommended until license clarified |

**Inspected commits (fetched 2025-12-29):**

- `qodo-ai/pr-agent` @ `fec6b0c2cdd7ac715af7f2d55879fdf080dcc1bd`
- `Automattic/pr-review-agent` @ `27c55c5666577ca86584e10957428ff7f07d0f35`

### 2) “Review plumbing”: diff-filtering, SARIF, and PR annotations

| Tool                              | License | Interface + outputs                                                                                              | Why it’s high-leverage for AH                                                                                   |
| --------------------------------- | ------- | ---------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- |
| reviewdog (`reviewdog/reviewdog`) | MIT     | CLI; consumes many linter formats; supports **SARIF 2.1.0** (`-f=sarif`) and diff filtering (`-diff="git diff"`) | Converts “raw verifier noise” into “reviewable findings on changed lines”; ideal for “review packet” generation |

**Inspected commit:** `reviewdog/reviewdog` @ `61641e393bd4d0095934659e5d99d8f34281eac8`.

### 3) Diff UX (human review ergonomics)

These don’t “do” review, but dramatically improve the operator’s ability to understand changes.

| Tool                              | License | What it does                      | Why it matters                                                                     |
| --------------------------------- | ------- | --------------------------------- | ---------------------------------------------------------------------------------- |
| delta (`dandavison/delta`)        | MIT     | Best-in-class `git diff` pager    | Makes review less painful in terminal; useful for AH TUI/terminal-driven operators |
| difftastic (`Wilfred/difftastic`) | MIT     | Structural diff using tree-sitter | Helps spot semantic changes; useful for “review order” UX and human comprehension  |

**Inspected commits:**

- `dandavison/delta` @ `acd758f7a08df6c2ac5542a2c5a4034c664a9ed8`
- `Wilfred/difftastic` @ `cba6cc5d5a0b47b36fdb028a87af03c89d1908b4`

### 4) Structural search + safe refactors (agentic rewrite primitives)

| Tool                           | License | Interface + outputs                                 | Why it’s agentic                                                                              |
| ------------------------------ | ------- | --------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| ast-grep (`ast-grep/ast-grep`) | MIT     | CLI; tree-sitter; rules in YAML; supports rewriting | Lets “agents” apply deterministic refactors (or constrain LLM edits to known-safe transforms) |

**Inspected commit:** `ast-grep/ast-grep` @ `80f9c2be2931494f91e4bbc72fd988d8c8d4d15c`.

### 5) Security + supply chain scanning (review-stage blockers)

Security checks become dramatically more valuable in agentic workflows because the agent can generate large diffs quickly.

| Tool                               | License    | Interface + outputs                                  | Why it’s good for AH                                                                         |
| ---------------------------------- | ---------- | ---------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| Semgrep (`semgrep/semgrep`)        | LGPL-2.1   | CLI; JSON output; large rules ecosystem              | High-signal security/static-analysis findings; pairs well with reviewdog/SARIF storage       |
| Gitleaks (`gitleaks/gitleaks`)     | MIT        | CLI; supports `--report-format json/junit/sarif/...` | Secrets scanning is an essential “don’t ship this” gate; easy to run in sandboxes            |
| OSV-Scanner (`google/osv-scanner`) | Apache-2.0 | CLI; supports `--format json/sarif/...`              | Multi-ecosystem vuln scanning from lockfiles/SBOMs; SARIF output is ideal for review packets |
| Trivy (`aquasecurity/trivy`)       | Apache-2.0 | CLI; supports SARIF (and other report formats)       | Broad scanner for repo/filesystem/container images; works as a “fat verifier” in the harness |

**Observed HEAD commits (fetched 2025-12-29):**

- `semgrep/semgrep` @ `32053053778bab05024862d9dd0eb684ab40359b`
- `gitleaks/gitleaks` @ `b66ac75e4fa93d86d78fccd6e2f36d2c0698b2a2`
- `google/osv-scanner` @ `d57b6b6155184957337ae914e64c6fc7fcf346a1`
- `aquasecurity/trivy` @ `43d4e5597b8ea044f230ea05a5be954b669c8dad`

### 6) CI/workflow linting (keeps “agent changes” shippable)

| Tool                            | License | Interface | Notes                                                                                                    |
| ------------------------------- | ------- | --------- | -------------------------------------------------------------------------------------------------------- |
| actionlint (`rhysd/actionlint`) | MIT     | CLI       | Lints GitHub Actions workflows; explicitly integrates with reviewdog and checks common security footguns |

**Observed HEAD commit (fetched 2025-12-29):** `rhysd/actionlint` @ `682839870f7880f26b613945611dec8cd4760b49`.

### 7) Git hosting glue (optional)

| Tool                   | License | Why it’s useful                                                                                            |
| ---------------------- | ------- | ---------------------------------------------------------------------------------------------------------- |
| GitHub CLI (`cli/cli`) | MIT     | Can turn an AH “review packet” into posted PR comments/checks; useful for a GitHub-first integration story |

---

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

---

## Test Writing (generation, quality, and reliability gates)

In agentic workflows, tests serve three roles:

1. Guardrails (prevent regressions)
2. Reward signal (tell the agent what “done” means)
3. Review compression (passing tests replace a lot of human scrutiny)

### 1) E2E / acceptance tests

| Tool                                | License    | What it does                 | Why it matters                                                                 |
| ----------------------------------- | ---------- | ---------------------------- | ------------------------------------------------------------------------------ |
| Playwright (`microsoft/playwright`) | Apache-2.0 | Browser automation + tracing | Best OSS option for acceptance tests; traces are ideal “off-context artifacts” |

### 2) Integration tests with real dependencies

| Tool                                                   | License        | What it does                                   | Why it matters                                                    |
| ------------------------------------------------------ | -------------- | ---------------------------------------------- | ----------------------------------------------------------------- |
| testcontainers-rs (`testcontainers/testcontainers-rs`) | MIT/Apache-2.0 | Rust integration tests with containerized deps | Makes “agent wrote it” changes verifiable with realistic services |

### 3) Spec → tests (automatic test generation)

| Tool                                       | License | What it does                                    | Why it matters                                                                    |
| ------------------------------------------ | ------- | ----------------------------------------------- | --------------------------------------------------------------------------------- |
| Schemathesis (`schemathesis/schemathesis`) | MIT     | Generates/fuzzes API tests from OpenAPI/GraphQL | Turns spec drift into failing tests; powerful for “spec-driven development” loops |

### 4) Test quality: mutation testing

| Tool                                       | License | What it does              | Why it matters                                                                          |
| ------------------------------------------ | ------- | ------------------------- | --------------------------------------------------------------------------------------- |
| cargo-mutants (`sourcefrog/cargo-mutants`) | MIT     | Mutation testing for Rust | Forces tests to assert meaningful behavior; strong antidote to “agent wrote weak tests” |

**Inspected/observed commits:**

- `microsoft/playwright` @ `fac3632ac65c2f49e744ddec0f297b42a80b9ce2`
- `testcontainers/testcontainers-rs` @ `f86fbc4f6d1bee2addc0db86df656cc041ef946d`
- `schemathesis/schemathesis` @ `441fbc226f8ae8a906bdb8f2f52295cc7bc83796`
- `sourcefrog/cargo-mutants` @ `3dd69896d3fbfd9181e66f5d5965a19ace2a3874`

---

## Practical Shortlist (what to integrate first)

If we want a small set of high-leverage additions that fit AH’s thesis and are cheap to integrate:

1. **reviewdog**: normalize and diff-filter linter output; store SARIF as artifacts.
2. **gitleaks + osv-scanner**: stop “obvious bad” from shipping; both support SARIF.
3. **vale**: enforce durable spec quality (especially useful for `.status.org` workflows).
4. **ast-grep**: enable deterministic refactors and constrain agent edits to safe transformations.
5. **vacuum** (if OpenAPI-heavy): change detection filtering is extremely compatible with agentic review.
6. **playwright** (for UI/API acceptance): traces become review artifacts.
7. **cargo-mutants** (Rust-heavy repos): mutation testing catches “tests that don’t test”.

Everything above composes cleanly with:

- AH’s **review agent** prompts (evidence-driven) and
- AH’s audit/time-travel primitives (store logs, index them, replay deterministically).
