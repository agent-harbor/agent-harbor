<!--
Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# How to Work with JUnit XML Test Output

cargo-nextest is configured (`.config/nextest.toml`) to emit JUnit XML on every
test run. The XML files capture pass/fail status, execution time, and — for
failed tests — the captured stdout/stderr output.

## Where files are generated

| Profile   | File                               |
| --------- | ---------------------------------- |
| `default` | `target/nextest/default/junit.xml` |
| `single`  | `target/nextest/single/junit.xml`  |

Both paths are already covered by `.gitignore`.

## Quick start

```bash
# Run tests (JUnit XML is generated automatically)
just test-rust                          # full suite → default profile
just test-rust-single my_test_name      # single test → single profile

# Inspect results
just test-results                       # pass/fail/skip/error summary
just test-results-failed                # list failed tests
just test-results-failures              # print captured output of failures
just test-results-output my_test_name   # output of a specific test
```

## Profile selection

By default the script auto-detects which JUnit file was written most recently,
which is right for triage of the run you just made. A check of what a commit's
full suite did (a completion criterion, a gate) names the profile instead
(`--profile default`), so that a later single-test run cannot stand in for it.
Override with `--profile` or `--junit-path`:

```bash
just test-results --profile single
just test-results --junit-path path/to/junit.xml
```

## All available targets

| Target                            | Description                                       |
| --------------------------------- | ------------------------------------------------- |
| `just test-results`               | Summary counts and timing                         |
| `just test-results-failed`        | List failed/errored tests with first-line message |
| `just test-results-passed`        | List passed tests with execution time             |
| `just test-results-skipped`       | List skipped tests                                |
| `just test-results-failures`      | Print full captured output of failed tests        |
| `just test-results-output <name>` | Print captured output for a matching test         |

Each target accepts extra flags forwarded to the parser script (e.g.
`--profile`, `--junit-path`).

## JUnit XML format reference

The XML follows the [JUnit XML schema][junit-schema] with nextest extensions.
Key elements:

- `<testsuite>` — one per Rust crate/binary
- `<testcase>` — one per `#[test]` function
  - `classname` — crate/module path
  - `name` — test function name
  - `time` — wall-clock seconds
- `<failure>` / `<error>` — present when a test fails
- `<system-out>` / `<system-err>` — captured output (only stored for failures
  when `store-failure-output = true`)

[junit-schema]: https://github.com/testmoapp/junitxml
