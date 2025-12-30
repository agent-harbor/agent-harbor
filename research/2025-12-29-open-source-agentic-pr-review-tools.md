<!-- cspell:ignore actionlint aquasecurity ast-grep CodeQL cyclonedx dandavison difftastic footguns gitleaks log4brains nextest OpenAPI qodo reviewdog SARIF Schemathesis semgrep sourcefrog stoplightio terrastruct Testcontainers textlint thomvaill Trivy typos udeps vale vacuum -->

# Open-Source / Free Tools for Agentic PR Review — Agent Harbor Integration Notes

Date: 2025-12-29

This memo was split from `research/2025-12-29-open-source-agentic-review-spec-test-tools.md:1` to keep PR review tooling separate from spec/test tooling.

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

## Practical shortlist (PR review)

If we want a small set of high-leverage additions that fit AH’s thesis and are cheap to integrate:

1. **reviewdog**: normalize and diff-filter linter output; store SARIF as artifacts.
2. **gitleaks + osv-scanner**: stop “obvious bad” from shipping; both support SARIF.
3. **actionlint**: keep workflow edits shippable and flag common CI footguns.
4. **ast-grep**: enable deterministic refactors and constrain agent edits to safe transformations.
5. **delta / difftastic**: reduce the cost of human review when diffs get large.
