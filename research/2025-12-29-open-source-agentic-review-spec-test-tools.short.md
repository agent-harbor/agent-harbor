<!-- cspell:ignore actionlint adr-tools ast-grep difftastic gitleaks log4brains OpenAPI reviewdog SARIF Schemathesis semgrep Testcontainers Trivy vale vacuum -->

# TL;DR — OSS/free tools for agentic code review/specs/tests (Agent Harbor)

- This memo is now split into three focused notes: `research/2025-12-29-open-source-agentic-pr-review-tools.md:1`, `research/2025-12-29-open-source-agentic-spec-writing-tools.md:1`, `research/2025-12-29-open-source-agentic-test-writing-tools.md:1`.
- The “easy integrate” frontier is **verifiers + artifacts**: run tools in-sandbox, store raw logs off-context, feed compact indexes into AH review agents.
- Best review plumbing: **`reviewdog`** (diff-filtering + SARIF), plus **`delta`/`difftastic`** for terminal diff UX.
- Best deterministic refactor primitive: **`ast-grep`** (tree-sitter rules + rewrites) to constrain agent edits.
- Best security gates: **`gitleaks`**, **`osv-scanner`** (SARIF/JSON), plus **`semgrep`** and **`trivy`** as broader scanners.
- Best spec writing helpers: **`vale`** (supports Org + JSON output), **ADR tooling** (`log4brains` / `adr-tools`), **OpenAPI lint** (`vacuum` change-detection, `spectral`).
- Best test-writing/quality loop tools: **`playwright`** (traces as artifacts), **`testcontainers-rs`**, **`schemathesis`** (spec→tests), **`cargo-mutants`** (mutation testing).
