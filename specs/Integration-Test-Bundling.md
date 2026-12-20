# Integration Test Bundling

How a crate's integration tests (`tests/*.rs`) are grouped into test
binaries. Cargo's default makes every file under `tests/` its own test
target, and every target links its own copy of the crate and of its whole
dependency closure. In this workspace that was 2,780 integration-test
binaries, `ah-cli` alone 565 of them at about 119 MiB each, so most of a test
build's link time and most of its target directory were copies of the same
code. This spec states how the tests are linked instead.

The mechanical conversion is `scripts/bundle_integration_tests.py`. The
target directory those binaries land in, and what removes them, is
[Cargo-Target-Lifetime.md](Cargo-Target-Lifetime.md).

## Measured, 2026-12-19

`ah-credentials`, 33 integration-test files, on a 32-thread host with
`cargo build --tests -j 8`, `CARGO_INCREMENTAL=0`, `debug = 0`, dependencies
already built. Wall times include Cargo's freshness checks of the ~660
dependency units.

| quantity                                       | 33 binaries | 1 binary |
| ---------------------------------------------- | ----------- | -------- |
| test binaries, total size                      | 994 MiB     | 117 MiB  |
| rebuild of the crate's lib and tests, wall     | 134 s       | 71 s     |
| — sum of the crate's unit times                | 844 s       | 76 s     |
| `src/lib.rs` touched, wall                     | 202 s       | 67 s     |
| — sum of the crate's unit times                | 1,232 s     | 75 s     |
| one test file touched, that file's binary only | 9–12 s      | 14 s     |
| tests listed by nextest (same tests, renamed)  | 944         | 945      |

Bundling costs a few seconds on the edit-one-test loop and saves most of
every other build: the binary that loop rebuilds compiles all 33 files, but
the link, which dominates, happens once.

### 36 crates, one bundle each, 2026-12-20

36 crates with 363 integration-test files (`ah-credentials` among them;
`ah-plugin-host` once its helper stopped exporting a macro), on the same
host and settings, each tree built from an empty target directory
(`cargo build --tests -j 8 -p …`), then listed and run with nextest
(default profile, `--test-threads 8`, the workspace's own
`.config/nextest.toml`, rewritten by `scripts/bundled_filters.py` for the
bundled tree).

| quantity                              | per-file         | bundled |
| ------------------------------------- | ---------------- | ------- |
| test binaries (integration)           | 420 (363)        | 93 (36) |
| integration-test binaries, total size | 10.4 GiB         | 2.1 GiB |
| build from an empty target, wall      | 1,089 s, 1,163 s | 1,110 s |
| tests listed                          | 5,345            | 5,381   |
| tests run (not `#[ignore]`d)          | 5,335            | 5,371   |
| nextest run, wall                     | 400 s            | 419 s   |

The bundled tree lists the same 5,345 tests, each under its new name, with no
change to which tests are ignored. The 36 extra tests are the
`every_test_file_is_bundled` guards. The build from an empty target is
dominated by the dependencies and does not change. The saving is in what
the integration-test binaries occupy and in every rebuild after a library
change (see `ah-credentials` above).

Test by test, 7 of the per-file passes failed bundled. 4, in
`ah-session-supervision`, were caused by bundling: the tests re-run
themselves through `ah_proc_contain::contract::isolated` with a bare test
name (see "Tests that re-run their own binary"), and the script now
refuses that crate until they use `module_path!()`. The other 3 do not
depend on the layout. `ah-credentials`'
weekly admission test (X15) took 42 s of its 60 s timeout per-file
and timed out bundled, and `ah-l10n-tests`' two `build_matrix` tests race on
a fixture directory that every test process recreates.
Every other failure (81 per-file, 86 bundled, the same tests) comes from the
host and the run's environment, not from bundling: helper binaries that
`just build-rust-test-binaries` builds, rendering snapshots of
`agent-activity-integration`, a login browser and a delegated systemd
scope.

### `ah-cli` and `ah-rest-server`: bundle size, 2026-12-19 and 2026-12-20

Each row builds one test target of the crate, its library and dependencies
already built, `-j 8`. A "bundle of N" declares N consecutive test files as
modules; a per-file binary is one file's own target.
Unit times are Cargo's timings for the test target alone.

| crate (test files)     | target                              | size      | unit time |
| ---------------------- | ----------------------------------- | --------- | --------- |
| `ah-rest-server` (458) | per-file binary, mean of 12         | 461 MiB   | 11.1 s    |
|                        | bundle of 35                        | 604 MiB   | 20.9 s    |
|                        | bundle of 35, one file touched      | 604 MiB   | 22.4 s    |
|                        | per-file binary, that file touched  | 520 MiB   | 8.0 s     |
| `ah-cli` (565)         | per-file binary, mean of 24         | 143 MiB   | 7.0 s     |
|                        | bundle of 18                        | 557 MiB   | 12.9 s    |
|                        | bundle of 35                        | 604 MiB   | 20.0 s    |
|                        | bundle of 18, one file touched      | 557 MiB   | 14.0 s    |
|                        | bundle of 35, one file touched      | 604 MiB   | 20.5 s    |
|                        | per-file binaries, one file touched | 2–562 MiB | 2.0–8.8 s |

35 files cost one 604 MiB binary and about 20 s, against about 16 GiB and
390 s (`ah-rest-server`) or 5 GiB and 245 s (`ah-cli`) as per-file binaries.
In the edit-one-test loop a bundle of 35 recompiles in about 20 s, against
2 to 9 s for that file's own binary. The `ah-cli` bundle of 70 could not be
built: it declares test files that include `llm-api-proxy`'s test helpers,
which use `crate::` paths (see "Test helpers' macros stay in textual
scope").

In `ah-cli`, touching any test file also re-ran the crate's build script
and rebuilt its library and binaries, about 160 s of the 200 s wall time,
bundled or not: `crates/ah-cli/build.rs` prints no `cargo:rerun-if-changed`,
so Cargo reruns it when any file of the package changes
(<https://doc.rust-lang.org/cargo/reference/build-scripts.html#rerun-if-changed>).
`ah-tui`, `ah-local-db`, `ah-command-trace-e2e-tests`,
`ah-notification-routing`, `ah-key-custody`, `ah-vault` and `ah-l10n-tests`
have the same gap. It costs more in that loop than bundling saves or
adds, and is fixed separately.

## Requirements

IDs in this document use the namespace `ITB` (Integration Test Bundling).

### ITB-AREQ1: Bundling granularity is chosen from measurements

How many test binaries a crate's integration tests link into is decided per
crate from measured build numbers, balancing (1) the speed of an agent's
edit-and-rerun loop, (2) CI speed and (3) the end-user experience. The
numbers behind each choice are recorded in this document. Operator
decision q-20261218T215637-4eb49f (2026-12-18).

## Design

### One bundle per crate by default

A crate with two or more files under `tests/` sets `autotests = false` and
declares one `[[test]]` target, `tests/integration.rs`, which declares every
other `tests/*.rs` file as a `#[path]` module. Each test then runs as
`<package>::integration <file stem>::<test path>` where it used to run as
`<package>::<file stem> <test path>`. nextest still runs every test in its
own process, so isolation does not change.

### An undeclared test file fails a test

With `autotests = false`, Cargo compiles a file under `tests/` only when a
bundle declares it. The first bundle root carries
`every_test_file_is_bundled`, which fails while a `tests/*.rs` file is
declared by no bundle, so a new file cannot silently stop running.

### References to a bundled file's old binary move with it

A file's old binary name stops existing, so every reference to it moves to
the bundle in the same change: nextest filtersets, `--test <stem>` in
recipes, scripts and CI workflows, and run instructions in comments and
living documentation. Milestone status lines and issues record what was run
at the time and are not rewritten.

`scripts/bundled_filters.py` rewrites a nextest configuration's filtersets
predicate by predicate: `binary(<m>)` gains
`binary_id(=<pkg>::<bundle>) & test(/^<stem>::/)` for each bundled file
whose old binary `<m>` matched, and a `test()` matcher that the new
`<stem>::` prefix could fool (an exact name, an anchored regex, a substring)
is applied after that prefix inside the bundles that hold a test the
filterset selected. nextest refuses a configuration in which a `binary()`
matcher matches no binary of the workspace ("operator didn't match any
binary names"), so a `binary()` predicate whose matcher named only bundled
files is dropped; whether a matcher still matches is read from the
workspace's targets (`cargo metadata`). For each filterset it keeps
the smallest rewrite under which the old filterset over the old test ids and
the new one over the bundled ids select the same tests, and reports any
filterset it cannot rewrite exactly.

### Tests that re-run their own binary

A test that starts its own executable to run one test in a child process
(`current_exe()` with `--exact <name>`) must pass the name with its module
path, derived from `module_path!()`, so the child runs that test whether the
file is its own binary or a module of a bundle. The script refuses a crate
until its tests do this.

The same holds for a test that re-runs itself through a library helper,
such as `ah_proc_contain::contract::isolated(<name>, …)`, which re-executes
the test binary with `--exact <name>` to enter a delegated systemd scope.
Given a bare function name in a bundle, the child matches no test and exits
0, so the test fails without its body ever running. The script refuses a
test file that uses such a helper (it keeps a list) without `module_path!()`.

### Test helpers' macros stay in textual scope

A `#[macro_export]` macro in a test file or a helper module is exported at
the crate root. In a bundle that root is the bundle's, so a helper that
several test files include defines it there once per file, and bare
invocations inside the file modules no longer find it. Test helpers declare
such macros without `#[macro_export]`, and test files include the helper as
`#[macro_use] mod <helper>;`, which works in both layouts. The script
refuses a crate that still exports one.

Both rules cover every helper a test file can include: the files under
`tests/<dir>/`, and any file a `#[path]` attribute names, followed
transitively, wherever it lives. `ah-cli`'s tests include
`llm-api-proxy`'s test helpers that way, and their `crate::support` names
the bundle root once bundled.

### Large crates get several bundles

`ah-cli` and `ah-rest-server` hold about 870k lines of integration tests.
One bundle each would put every test file into one compilation unit, whose
front end is serial, so a one-line test edit would recompile hundreds of
thousands of lines. They are split into K bundles each, K chosen from the
bundle-size measurements above (ITB-AREQ1).

### Focused runs build one bundle

`just test-rust-package-focused` and the `dev-bin/cargo` guard
(`scripts/focused_test_targets.py`) bound a filter naming a bundle
(`binary(<bundle>)`) to `--test <bundle>`, as for any test target.

People and agents keep naming a file's old binary. The guard rewrites
`--test <stem>`, `binary(<stem>)` and `binary_id(<pkg>::<stem>)` of a
bundled file to the bundle that holds it, confined to
`test(/^<stem>::/)`, and says so on standard error; without that, Cargo
would stop at an unknown target and a filterset would select nothing. A
package counts as too heavy to build whole for a filtered run by its number
of test files, not of test targets, so bundling does not lift that guard.

The scripts' own tests run with `just test-integration-test-bundling`.

## Out of scope

- Unit tests in `src/` (`#[cfg(test)]`), which are already one binary per
  crate.
- Benchmarks and examples.
- Crates under `platform/`, a separate workspace with its own pin.
