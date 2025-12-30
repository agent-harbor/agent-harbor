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

## Split notes (PR review vs specs vs tests)

This memo is now split into three focused notes:

- PR review tools: `research/2025-12-29-open-source-agentic-pr-review-tools.md:1`
- Spec writing tools: `research/2025-12-29-open-source-agentic-spec-writing-tools.md:1`
- Test writing tools: `research/2025-12-29-open-source-agentic-test-writing-tools.md:1`

Commercial agentic review tools are tracked separately in:

- `research/2025-12-30-commercial-agentic-pr-review-tools.md:1`

## Practical shortlist (what to integrate first)

### PR review

1. **reviewdog**: normalize and diff-filter linter output; store SARIF as artifacts.
2. **gitleaks + osv-scanner**: stop “obvious bad” from shipping; both support SARIF.
3. **actionlint**: keep workflow edits shippable and flag common CI footguns.
4. **ast-grep**: enable deterministic refactors and constrain agent edits to safe transformations.

### Spec writing

1. **vale**: enforce durable spec quality (especially useful for `.status.org` workflows).
2. **vacuum / spectral**: treat OpenAPI as executable spec and lint only what changed.
3. **adr-tools / log4brains**: make decisions durable and reviewable.

### Test writing

1. **playwright**: acceptance tests with traces as review artifacts.
2. **testcontainers-rs**: integration tests that exercise real dependencies.
3. **schemathesis**: spec → generated tests/fuzzing for drift detection.
4. **cargo-mutants**: mutation testing as an antidote to weak tests.

Everything above composes cleanly with:

- AH’s **review agent** prompts (evidence-driven) and
- AH’s audit/time-travel primitives (store logs, index them, replay deterministically).
