<!-- cspell:ignore Playwright Schemathesis sourcefrog Testcontainers testcontainers-rs -->

# Open-Source / Free Tools for Agentic Test Writing — Agent Harbor Integration Notes

Date: 2025-12-29

This memo was split from `research/2025-12-29-open-source-agentic-review-spec-test-tools.md:1` to keep test-writing tooling separate from PR review and spec tooling.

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

## Practical shortlist (test writing)

1. **playwright**: acceptance tests with traces as review artifacts.
2. **testcontainers-rs**: integration tests that exercise real dependencies.
3. **schemathesis**: turn API specs into generated tests/fuzzing.
4. **cargo-mutants**: keep tests honest against “agent wrote weak assertions”.
