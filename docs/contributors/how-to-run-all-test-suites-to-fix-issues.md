# How to Run All Test Suites to Fix Issues

This guide describes how to drive **every** automated test suite in the
Agent Harbor monorepo to a green state, and the standards that fixes must
meet. It is written for a contributor (human or agent) whose job is _not_
"make the command exit 0" but "make the product correct, and prove it with
strong tests".

## The Standard (read this first)

When a suite fails, the goal is a **production-ready** fix. That means:

- **Find the root cause.** A failing assertion is a symptom. Trace it to the
  actual defect — in product code, test harness, fixture, or environment —
  before touching anything. "It passes now" is not evidence of a fix; an
  explanation of _why it failed and why the change addresses that_ is.
- **Do not disable tests.** No new `#[ignore]`, no commenting-out, no
  deleting a failing test, no `.skip`/`it.skip`/`test.skip`, no `xfail`, no
  narrowing a test filter to dodge the failure.
- **Do not weaken assertions.** Don't loosen an exact match to `contains`,
  don't widen a tolerance, don't replace a value check with a
  non-null check, don't lower an expected count. Assertions must stay
  **grounded in the product specs** (`specs/`), not in whatever the code
  currently happens to emit.
- **Do not rely on graceful skips.** The repo has a deliberate skip
  mechanism (`ci-skip-tracker`, see
  [how-to-skip-tests-in-CI.md](./how-to-skip-tests-in-CI.md)) for tests that
  genuinely cannot run in a given environment (no FUSE, no GPU, no root). A
  skip is acceptable **only** when the prerequisite is truly unavailable on
  the current machine and the skip is recorded and surfaced. It is **never**
  an acceptable way to make a real failure disappear. If a test _can_ run
  here, it _must_ run — provision the prerequisite instead of skipping.
- **Strengthen, don't paper over.** If a test was passing for the wrong
  reason (asserting on a stale value, or skipping silently), fixing it to be
  correct is in scope even if it was "green" before.

If a fix would violate any of the above, stop and escalate instead — the
correct outcome may be a product-code change, not a test change.

## Two Repositories, One Test Suite

"Green" spans **two** repositories. The commercial platform lives in the
private `platform/` git submodule, which is a **separate Cargo workspace with
its own `Cargo.lock`** — so `cargo nextest run --workspace` from the monorepo
root does not, and cannot, reach its tests, even though this workspace compiles
its crates as dependencies. The two also depend on each other **in both
directions**: `crates/ah-rest-server` consumes `ah-auth` + `ah-platform-api`,
and `platform/crates/ah-platform-api` consumes our `ah-local-db`.

The `just` targets hide this. Each of these covers **both** workspaces:

| Target                                  | Platform coverage                                                                                                            |
| --------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `just test-rust`                        | Runs the platform workspace as a second leg, against a real Postgres. Both legs always run; the recipe fails if either does. |
| `just test-rust-package <crate>`        | Routes to whichever workspace owns `<crate>` (probed with `cargo metadata`, no build).                                       |
| `just test-rust-single <name>`          | Falls through to the platform workspace when the name matches nothing here.                                                  |
| `just check`                            | Type-checks both, plus asserts dependency alignment (below).                                                                 |
| `just lint-rust`, `just fmt-rust-check` | Separate clippy / rustfmt pass over the platform workspace.                                                                  |
| `just webui-test-unit`                  | `webui/app/vitest.config.ts` globs in the platform's viewmodel suites when the submodule is checked out.                     |
| `just test-results-*`                   | Reads `platform/target/nextest/` as well as ours.                                                                            |
| `just test-all`                         | Delegates to `just test-rust`, so it inherits the platform leg.                                                              |

Platform-only entry points, when you want to iterate without paying for this
workspace:

```bash
just test-platform                 # full platform suite, ephemeral Postgres
just test-platform-single <name>   # one test by name
just test-platform-package <crate> # one platform crate
```

Two consequences worth knowing:

- **The `*_pg` suites only mean something with a live Postgres.** The platform's
  forced-RLS identity/billing/admin corpus uses panic-not-skip discipline: with
  no `DATABASE_URL` those tests _skip_, and the suite goes green while proving
  nothing about the code the platform mostly exists to protect. `just
test-platform` stands up a throwaway forced-RLS-capable cluster via
  `scripts/with-ephemeral-postgres.sh` so they actually execute. A bare
  `cargo test` inside `platform/` does not. This is a concrete instance of the
  "do not rely on graceful skips" rule above.
- **A change in one repo can only break the other's tests.** That is what the
  cross-repo CI jobs exist for — see
  [Cross-Repo Invariants](#cross-repo-invariants).

### Hygiene needs a second `prek` run

`prek` operates on the git index of the repo it runs in, and a submodule appears
in the parent's index as a single gitlink rather than as files. So
`prek run --all-files` at the monorepo root **never sees `platform/`'s
contents** — its own config does. Run both:

```bash
prek run --all-files              # this repo
cd platform && prek run --all-files   # the commercial platform
```

`platform/.pre-commit-config.yaml` carries the same hook set as the parent's
(minus the ones for languages it does not contain), and shares the parent's
configuration rather than forking it — its `.cspell.json` imports the parent's
dictionary and adds a platform-only overlay for commercial/legal vocabulary, and
eslint/prettier/markdownlint run against the parent's configs. So add
engineering vocabulary in the parent with `just allow-words <word>`, and
commercial or legal terms to `platform/.cspell.json`.

Note that `just lint-rust` and `just fmt-rust-check` already cover the
platform's _Rust_ from the parent, since they invoke Cargo against its manifest
directly. The second `prek` run is what adds its TypeScript, Markdown, spelling,
TOML, and SPDX headers.

## Environment Prerequisites

All suites assume the **Nix dev shell** (the repo's `direnv`/`flake.nix`
`default` devshell). Confirm before running anything:

```bash
echo "$IN_NIX_SHELL"      # should be "impure" (or "pure")
just --version            # just is the canonical task runner
cargo-nextest --version   # Rust test runner
yarn --version            # Yarn Berry (PnP) for JS workspaces
node --version
prek --version            # pre-commit-compatible hook runner
```

CI runs **everything through `just` targets** by policy (see the header
comment in `.github/workflows/ci.yml`), so any command below reproduces CI
exactly. If a target works in CI but not locally, the difference is almost
always the environment — fix the environment, not the test.

Key environment flags:

- `AH_DEV_MODE=1` — selects this checkout's test snapshots daemon and isolates
  daemon sockets, mount points and state per checkout so concurrent runs don't
  cross-fire. Every test entry point sets it itself (`scripts/run-test-suite.sh`,
  the nextest resource-guard setup script, `dev-bin/cargo` for `cargo test`, the
  test-daemon and harness scripts); the dev shell deliberately does not, so an
  `ah` you run there outside a test reaches the production daemon
  (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Development Mode").
- `GITHUB_ACTIONS` — activates the `ci-skip-tracker` skip path. Only CI
  runners set it ([how-to-skip-tests-in-CI.md](how-to-skip-tests-in-CI.md)),
  so in the dev shell environment-gated tests actually attempt to run (and you
  discover what's missing) rather than silently recording a skip.

> ⚠️ **Host-side scope warning.** `just test-all` runs the _entire_ workspace
> validation stack. Prefer the per-suite targets below for issue fixing. Start
> Rust triage with `just test-rust`, then use focused `just test-rust-single`
> and `just test-rust-package` commands while iterating.

### Replaying a failed CI run at the same metacraft-github-actions revision

The Windows jobs of `ci.yml` and `release.yml` run `setup-reprobuild` and
`setup-dev-env` from a checkout of `metacraft-labs/metacraft-github-actions`
at the `workflow_dispatch` input `mga-ref`, which defaults to `dev`. They
follow `dev` rather than a pinned commit (operator decision (7),
2026-12-01, which replaced the full-SHA pins of bpp-answers-2026-11-25
Part 6). Pull request, merge-queue and tag runs have no inputs, so they run
whatever `dev` is when the job starts. GitHub's **Re-run jobs** does the
same, so it can pick up a newer `dev`.

To run a failed workflow again at the revision it used, read the commit from
the run's log or summary. The step "Report the metacraft-github-actions
revision" prints `metacraft-github-actions: mga-ref 'dev' (SHA:<40 hex>)`.
Pass that commit back as `mga-ref`:

```bash
gh workflow run ci.yml -R agent-harbor/agent-harbor --ref <branch-or-tag> -f mga-ref=<sha>
```

Dispatch `release.yml` the same way, adding its own inputs. Two limits apply.
`--ref` runs the head of that branch or tag, not the merge commit a pull
request run tested. And a commit from before 2026-12-01 still runs
`setup-nix` from the current `dev`. The pattern, the one-line `grep` that
reads the commit out of `gh run view --log`, and these limits are documented
once, in the actions repository's `README.md`, section "Following `dev`, and
replaying a run at the same revision". `tests/workflow_action_pins_contract.py`
keeps the workflows on this pattern.

## The Suites

Run them in roughly this order — cheapest signal first, so you fix lint and
fast unit failures before paying for the heavy compile-and-run suites.

### 0. Lint / format / hygiene — `prek run --all-files`

This is the `lint` CI job. It must be **fully green**.

```bash
yarn                      # CI runs `yarn && prek run --all-files`
prek run --all-files
(cd platform && prek run --all-files)   # the submodule has its own config
```

The second run is not optional — see
[Hygiene needs a second `prek` run](#hygiene-needs-a-second-prek-run) for why
the first cannot cover it.

Many hooks auto-fix (rustfmt, shfmt, prettier, taplo). Re-run until clean,
then review and stage the changes. Spell-check (`cspell`) failures are fixed
by correcting the typo, or — only for real domain terms — adding the word via
`just allow-words <word>`. Link-check failures use `just allow-urls <url>`
for URLs that are valid but fail automated probing. See
[how-to-fix-pre-commit-issues.md](./how-to-fix-pre-commit-issues.md).

### 1. Rust workspace tests — `just test-rust`

The largest suite. The target chain is:

```
just test-rust
  └─ clean-ci-skipped-tests      # reset skip tracker
  └─ build-rust-test-binaries    # compile all test binaries (heavy, slow cold)
  └─ build-loop-driver           # tsc-compile the loop driver helper
  └─ cargo nextest run ...       # leg 1: this workspace
  └─ just test-platform          # leg 2: the commercial platform workspace,
                                 #        against an ephemeral Postgres
```

**Both legs always run** — the platform leg is not skipped because leg 1 failed
— and the recipe exits non-zero if either failed, so a red platform suite cannot
hide behind a green parent one. `AH_SKIP_PLATFORM_TESTS=1` opts out of leg 2 when
you are deliberately iterating on this workspace alone.

Passing extra args to `just test-rust` **skips the platform leg** and says so.
Selectors written for this workspace do not transfer (an `-E 'package(ah-cli)'`
matches nothing over there), so a narrowed run is not widened to a workspace you
did not name. Narrow the platform side explicitly with `just test-platform <args>`.
Arguments reach nextest with their quoting intact, so a multi-term filter such as
`just test-rust-package ah-cli -E 'test(a) | test(b)'` works in every test recipe.

Useful narrower targets while iterating on one failure:

```bash
just test-rust-package <crate>          # single crate, in EITHER workspace
just test-rust-package-focused <crate>  # pure crate tests; skips global helper pre-build
just test-rust-rerun-failed             # re-run only what failed last time
just test-rust-single <substring>       # one test by name; falls through to platform
just test-rust-verbose                  # full output (this is what CI's `ci-test` mirrors)
just test-rust-shard <n> <total>        # reproduce a specific CI shard
just test-platform                      # the platform workspace alone
```

`test-rust-package` and `test-rust-single` are workspace-transparent: the first
probes membership with `cargo metadata` (manifests only, no build), the second
falls through when nextest reports "no tests to run" (exit code 4). So
`just test-rust-single m0b_schema_security` finds a platform-only test without
you needing to know which repo owns it. `test-rust-package-focused` is
**not** transparent — it is this workspace only.

JUnit output from the platform leg lands under `platform/target/nextest/`
(profiles `platform` and `platform-single`, defined in
`.config/nextest-platform.toml`). `just test-results-output <name>` searches
both trees, so failure triage works the same either side.

Use `just test-rust-package-focused` only when the selected tests do not spawn
Agent Harbor helper binaries from `target/debug`. Use `just test-rust-package`
when in doubt; it performs the global helper-binary pre-build first.

#### The resource guard — why bare `cargo nextest`/`cargo test` is blocked

Every `just test-*` target routes through `scripts/run-test-suite.sh`, and a
nextest setup script (`scripts/check-test-resource-guard.sh`) **hard-fails any
run that did not go through that wrapper**. When you hit it, read the header of
`scripts/run-test-suite.sh` — it explains the rationale in full. In short, the
wrapper:

- Derives a **worktree-specific `TMUX_TEST_SOCKET`** (hashed from the worktree
  root). PTY/TUI tests drive `tmux`; without a per-worktree socket, two
  checkouts running tests at once share one server and **cross-fire** — panes,
  windows, and agent processes from one worktree leak into another's captures.
  This is the single most common source of "flaky" TUI/recorder failures:
  tests that pass alone but fail when another worktree (or a wedged leftover
  one) is active — i.e. fail under load, pass in isolation.
- Runs the build and the tests under one **RunQuota lease** when the host has
  RunQuota (`runquota` with the `jobserver` verb and a running daemon), so
  several checkouts and agent sessions share the host's CPU and memory instead
  of each assuming every core is its own. cargo follows the lease's jobserver,
  and the granted width becomes `NEXTEST_TEST_THREADS` and `RUST_TEST_THREADS`
  (a smaller value you set yourself wins; a nextest profile that sets
  `test-threads`, such as `--profile single`, keeps its own).
  `AH_TEST_RUNQUOTA_WIDTH` sets the width (`N` or `MIN:PREF`, default `1:` the
  host's CPU count) and `AH_TEST_RUNQUOTA=off` (or `RQ=`) runs without a
  lease. `AH_TEST_MEMORY_LIMIT` (e.g. `16G`) is the memory the lease
  reserves: a **reservation, not a cap**. The daemon admits other work against
  it, but nothing stops a test that outgrows it. (The wrapper used to put the
  run in a systemd cgroup scope with that memory cap; the scope is gone, and a
  hard ceiling waits for RunQuota's own `--cap`.) Without RunQuota the run is
  unleased and the runners pick their own widths.
- Cleans stale Agent Harbor temp dirs on startup.

The guard only sees nextest runs: a bare `cargo test` runs no nextest setup
script, so it is not refused — it just skips all of the above. The
`verify-test-recipes-use-runner` pre-commit hook
(`scripts/check_test_recipes_use_runner.py`) therefore rejects any Justfile
recipe that runs `cargo test`, `cargo nextest run` or `cargo insta test`
outside the wrapper. A recipe that genuinely must run outside it states why in
its comment block with a `test-runner: exempt` line.

So: **always use `just test-*`.** If `just test-rust` is too broad or fills the
disk, narrow with `just test-rust-package` / `just test-rust-single` — do _not_
drop down to bare `cargo nextest`. When the guard fires, the fix is to switch to
a `just` target, not to work around the guard. The guard _can_ be bypassed with
`AH_TEST_RESOURCE_GUARD=1`, but that skips the tmux isolation, the RunQuota
lease and the xvfb/env setup; it is only safe when no other worktree is running tests and you
are not running PTY/TUI/recorder tests concurrently. Reaching for it to "just
run cargo directly" is how you manufacture cross-worktree flakes and then waste
hours chasing phantom bugs.

CI shards the suite (3 Linux shards, 1 macOS) and gates on a single
`Rust tests` job. To reproduce a CI shard exactly:
`just test-rust-shard 1 3` (the runner selects `AH_DEV_MODE=1` itself).

Some Rust tests are environment-gated through `ci-skip-tracker`
(`skip_in_ci!`/`skip_in_ci_async!`). Locally they attempt
to run. If one needs a daemon, filesystem, or binary, provision it:

```bash
just check-test-environment        # reports which capabilities are present/missing
just create-test-filesystems       # ZFS/Btrfs loopback test filesystems (needs root)
just start-ah-fs-snapshots-daemon  # snapshot daemon for AgentHarborFS sandbox tests
just build-cgroup-tests            # build helper binaries some tests exec
```

Do **not** let a test skip just because a prerequisite is missing — install or
start the prerequisite so the assertion actually executes.

### 2. WebUI — unit, scenario, E2E

Mirrors `.github/workflows/webui-tests.yml`. Unit and scenario are the
**required** gates; E2E/perf are browser-based.

```bash
just webui-test-unit       # ah-webui-ssr-sidecar vitest unit tests (required)
just webui-test-scenario   # webui/app YAML-driven scenario tests (required)
just webui-test-e2e        # Playwright E2E (webui/e2e-tests/start-servers.sh)
just webui-test-a11y       # axe-core WCAG AA
just webui-test-perf       # Core Web Vitals
just webui-test-storybook  # @storybook/test-runner smoke tests, every story (required)
just webui-test-all        # unit + scenario + Storybook + E2E — see below
```

`webui-test-all` is **not** "everything above": it depends on
`webui-test-unit`, `webui-test-scenario`, `webui-test-storybook`, and
`webui-test-e2e`. It does **not** pull in a11y or perf — run those two
explicitly when you want full local coverage.

#### Storybook smoke tests — `just webui-test-storybook`

`@storybook/test-runner` turns **every story into a test case**, renders it in
headless Chromium, and fails on two things: an uncaught render error, and any
`console.error()` the story emits. The console check is `postVisit` in
`webui/app/.storybook/test-runner.ts`, reading a collector installed by
`.storybook/preview.tsx`; `preVisit` resets it per story so one story's error
cannot fail the next. A story opts out with the `skip-console-errors` tag —
use that only when the error is genuinely the point of the story, not to
silence a real one.

Because the check is real, **a story that renders a component which fetches on
mount must stub the request**. Without a stub it hits the Storybook origin, 404s,
and any `console.error` on that path fails the story. Follow the decorator
pattern in `Navbar.stories.tsx` or `stories/auth/VerifyEmailPage.stories.tsx`:
swap `globalThis.fetch` for one that answers the specific endpoint from a
fixture, delegate everything else to the original, and restore it on cleanup.
This also makes the story document the populated state rather than a
permanent spinner. The `just` target boots its own Storybook on port
6099, waits for readiness, runs the suite, and kills the server on exit. Pass
`--junit` for JUnit XML.

This is the **only suite that exercises `webui/shared/dist`**, and that makes
it worth running by hand even though nothing gates on it. Every other WebUI
config — `webui/app/app.config.ts`, `webui/app/vitest.config.ts`,
`webui/app/.storybook/main.ts` — aliases `@agent-harbor/webui-shared` to
`webui/shared/src`, so unit, scenario, and E2E tests compile the shared package
from source and are blind by construction to defects in its published build
output. A concrete instance: `webui/shared/vite.config.ts` once lacked
`vite-plugin-solid-svg`, so the `?component-solid` glob query in
`Icon/iconsSources.ts` went unrecognized and every icon in `dist` was emitted as
a `data:image/svg+xml,…` string rather than a component. Rendering one through
`<Dynamic component={...}>` calls `document.createElement` with that string,
which throws `The tag name provided (...) is not a valid name`. With the bug
present the story suite reports **100 failed tests across 11 suites**; unit,
scenario, and the app build all stay green.

It runs in CI as the required `storybook-tests` job in `webui-tests.yml`, and
is part of `just webui-test-all`.

`webui/app/test-runner-jest.config.js` pins Jest's `roots` to the two
directories that hold stories (`webui/app/src`, plus `platform/src` when the
submodule is checked out). **If you add stories anywhere else, add the root
there too**, or they will silently not run. That file is also what makes the
suite able to exit 0 at all: with `roots` unset, Jest defaults to the monorepo
root, walks the whole tree for snapshots, finds ~1000 Rust `insta` `.snap`
files under `tests/e2e-tests/`, reports them as obsolete, and exits non-zero
even when every story passes. Note that `deploy-sites.yml` separately runs
`build:storybook` — that build is **not** a substitute, because it succeeds on
a broken component: a data-URI string is a valid module export and the failure
is a runtime render error. Before this job existed, that is exactly how the
icon regression shipped CI-green.

One known source of noise, so you don't mistake it for a regression (per
[Working a Failure to Root Cause](#working-a-failure-to-root-cause), step 3):
**re-running against a hand-started Storybook after a dependency change.** Vite
logs `Re-optimizing dependencies because lockfile has changed` and invalidates
in-flight module requests, producing a scatter of `Failed to fetch dynamically
imported module` failures across unrelated stories. Let the server settle and
re-run, or use the `just` target, which starts cold and waits for readiness.

#### Resource-backed stories and Solid's rethrow

A story whose component calls the REST API renders against the Storybook
origin, where `/api/v1/*` 404s. That is not automatically a test problem — it
is a realistic "backend is down" render, and the component is expected to
degrade rather than crash.

Watch for this specific trap when one does crash. A Solid resource accessor
**rethrows the fetcher's error on every read** once the fetch rejects
(`read()` in solid-js: `if (err !== undefined && !pr) throw err`). So the
natural-looking guards

```ts
resource() ?? fallback; // throws before `??` is reached
!resource() && !resource.error; // throws before `.error` is consulted
```

are both unreachable — the read throws first, and with no `ErrorBoundary` the
whole page goes down. `.error`, `.loading`, and `.state` are plain signal reads
and never throw, so consult them **before** touching the value:

```ts
const settled = () => (resource.error ? undefined : resource());
```

This produced a genuinely flaky story (`Pages/Settings › VoiceSettings`):
whether it failed depended on whether the rejection landed during the initial
render pass or after it. The fix was in the product, not the story — see
`webui/app/src/routes/__tests__/settings-voice-resource-errors.test.tsx`.

E2E/perf drive a real Chromium via Playwright and a Rust mock server
(`cargo build -p ah-rest-server --bin mock_server`). In headless Nix
environments wrap them in a virtual framebuffer:

```bash
just webui-install-browsers   # one-time Playwright browser install
./scripts/xvfb-run-test.sh bash -c "cd webui/e2e-tests && ./start-servers.sh"
```

The CI workflow currently marks E2E/perf `continue-on-error` pending a Nix
Chromium fix (PR #310). That is a CI infrastructure allowance, **not**
permission to leave product-level E2E failures unfixed. If a Playwright test
fails for a product reason (wrong DOM, broken route, bad contract), fix the
product. See [running-gui-tests.md](./running-gui-tests.md),
[Playwright-Development-Guide.md](../Playwright-Development-Guide.md), and
[wayland-headless-recording-issue.md](./wayland-headless-recording-issue.md).

### 3. Electron GUI — Playwright unit + integration

Mirrors `.github/workflows/electron-tests.yml`.

```bash
just electron-test           # unit + electron projects (build:dev first)
just electron-test-unit      # adapters / RPC / pure unit (no app launch)
just electron-test-integration   # launches Electron + mock WebUI server
just electron-test-mock      # ELECTRON_TEST_MODE=mock, Node mock server
just electron-test-production    # bundle layout: Electron spawns `ah webui`
just electron-test-all       # unit + integration (CI/full coverage)
just electron-test-xvfb      # wrap the suite in Xvfb for headless hosts
```

Integration tests need a display. On headless Linux use the `-xvfb` variant
(`electron-test-integration-ci` is the CI entry behind `xvfb-run-test.sh`).

### 4. Benchmarks compile/run — `just bench-nim` (and friends)

The benchmark harness must build and execute, even when we don't care about
the timing numbers. `bench-nim` exercises a full Nim compiler bootstrap
inside the AgentHarborFS/sandbox matrix — it's the canonical "does the benchmark
runner still compile and drive a real workload" check.

```bash
just bench-nim                # Nim bootstrap across the FS/sandbox matrix
just bench-ah-ci              # ~2 min CI-tier benches (lua, synthetic r/w)
just bench-providers          # provider availability sanity
```

`bench-nim` clones Nim's csources and runs `koch boot` — expect 5–15 min cold
and significant disk. A failure here is usually the harness
(`bench/ah_bench.py`, `bench/scripts/builtin/bench-nim-bootstrap.sh`) or a
missing sandbox prerequisite, not Nim itself.

When `bench-nim` exposes a sandbox or AgentHarborFS issue, do not iterate primarily
inside the full benchmark. First reduce the behavior to a standalone
regression in the E2E sandbox tests or the AgentHarborFS test suites. A focused test
has a much shorter cycle time, gives a clearer failure, and is the right place
to prove the product behavior. Re-run `bench-nim` after the narrow regression
passes to confirm the real workload is also fixed.

Useful homes for those narrow regressions:

- E2E sandbox scenario tests:
  `tests/e2e-tests/acp-client-runs-scenario/tests/`
- E2E sandbox scenario definitions:
  `tests/e2e-tests/acp-client-runs-scenario/scenarios/`
- AH CLI sandbox + AgentHarborFS workspace tests:
  `crates/ah-cli/tests/sandbox_workspace_agentharborfs_linux.rs`,
  `crates/ah-cli/tests/sandbox_workspace_agentharborfs.rs`,
  `crates/ah-cli/tests/sandbox_workspace_agentharborfs_macos.rs`, and
  `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`
- AgentHarborFS E2E crate: `crates/agentharborfs-e2e-tests/src/`
- AgentHarborFS core behavior tests:
  `crates/agentharborfs-core/src/tests/` and
  `crates/agentharborfs-core/src/test_*.rs`
- AgentHarborFS FUSE host integration tests:
  `crates/agentharborfs-fuse-host/tests/`

### 5. Cache substitution — `cache-substitution-windows`

The CI job of that name (in `.github/workflows/ci.yml`, Windows, self-hosted)
builds one from-source package with an empty Reprobuild store and action cache
and fails if any build action executed instead of being served from the
shared binary cache. It is the automated round trip of
`milestones/Reprobuild-Dev-Environment.milestones.org` M8.

**A red run is not automatically a regression.** When a key moves (a recipe
edit, a pin or toolchain bump, an engine fix), the cache holds nothing under
the new key until a build publishes it, so the first run after the change
fails. The job publishes what it built (when the repository's
`REPRO_PUBLISH_KEY` / `REPRO_PUBLISH_CERT` secrets are set), so **re-run it
first**. It is a defect only when it fails again on a run whose inputs already
have a published build: the same commit re-run, or a later commit that changed
nothing the failing action keys on (M8, "Expected failures, and why they
self-heal").

The `Judge the build report` step (and the job summary) names every action that
executed, why the cache did not serve it, and whether the run published it:

- `miss` with `weak=<hex>` — nothing under that key yet, or this host derives a
  different key than the publisher. A second miss at the same weak fingerprint
  after a publishing run means the hosts disagree on a key.
- `refused`, `restore-failed`, `lookup-failed` — a record exists but is wrong, a
  record's outputs could not be restored, or the cache could not be reached.
  The cache publishes the bytes of a package's public outputs only, so an
  intermediate action's record can be served only while nothing after it
  executes. A `restore-failed` usually points at a miss further down.
- `ineligible` / `unshareable` — the engine would not cache the result (for
  example `unblessed-entropy`), or cannot share it between hosts. Re-running
  does not heal these. An entropy refusal is admitted by the determinism probe
  on a second build in the same store, which the job runs after the verdict.

The `cache-substitution-windows-x64-*` artifact keeps the full build reports
for comparing one run with the next. To read a report locally:

```bash
just check-cache-substitution <report.json>    # the verdict CI prints
just test-check-cache-substitution             # the verdict's own tests
```

## Cross-Repo Invariants

Three invariants tie the two repos together. Each is cheap to check and
expensive to violate, because **breaking one leaves both repos' suites green**
while the shipped artifact differs from what was tested.

### Dependency alignment — `just check-workspace-dep-alignment`

The two workspaces resolve their dependencies against **separate lockfiles**, so
a crate shared across the boundary can be compiled against different versions
depending on which side built it. Cargo does not warn; both sides build and test
happily. This is not hypothetical: the platform resolved sqlx 0.8.6 while this
workspace resolved 0.8.0, so platform CI was testing `ah-platform-api` — and the
shared `ah-local-db` — against a sqlx the shipped `ah-rest-server` never links.

`scripts/check-workspace-dep-alignment.py` asserts the boundary-crossing crates
(the sqlx family, `libsqlite3-sys`) match. It is lockfile-only — no network, no
build — and is a prerequisite of `just check` plus a fail-fast CI step. On a
mismatch, realign the platform side and land it there first:

```bash
cargo update --manifest-path platform/Cargo.toml -p <crate> --precise <version>
```

Extend `_ALIGNED_CRATES` in that script when a crate starts appearing in the
public API of something shared across the boundary.

### The gitlink and the flake input are two pins of the same thing

`platform/` is pinned **twice**: by the git submodule gitlink, and by
`flake.lock`'s `platform` input. Nix package builds overlay platform crates from
`inputs.platform`, _not_ from the submodule checkout — so a stale input silently
builds packages against different code than Cargo uses. Bump both together:

```bash
git -C platform checkout <rev>
nix flake update platform          # moves flake.lock to the same rev
git add platform flake.lock
```

`ah-rest-server::platform_submodule_api_surface_stays_in_sync` guards this.
After any pin bump, run it before you push — it is fast and it is the one test
a submodule-only change is most likely to break:

```bash
just test-rust-package-focused ah-rest-server --test platform_submodule_api_surface
```

### Both CI directions, and what neither covers

- **parent → platform**: `ci.yml`'s `commercial-platform-pg` job runs
  `just test-platform` against a real Postgres, so a change here that breaks the
  commercial platform fails here. This matters because the platform's forced-RLS
  boot assertion iterates a table list that includes tables **this** repo's
  `ah-local-db` migrations create.
- **platform → parent**: `platform/.github/workflows/ci.yml`'s
  `parent-consumer-tests` job checks out this repo, overlays the PR's platform
  commit, and runs `just test-rust-package ah-rest-server --lib`. It is the only
  place that compiles `ah-rest-server` against a PR's platform code.

That second job is scoped to `--lib` deliberately, and the reason generalises:
the parent's own required gate does not run integration binaries on a generic PR
worker either, because tests needing plugin hosts, subprocess supervisors, or
other host services fail there for environmental reasons and **read as product
regressions**. Do not "fix" such a failure by changing the product — reproduce it
on a host that actually has the capability first. The integration suites that
do run in `ci.yml` are named one by one, next to the capability their runner
provides: `just test-ah-cli-integration-linux` on the Linux shard (the `ah`
binary and nothing else), `just test-sandboxed-session-suites-linux` on the
sandbox-isolation guest (user namespaces, user bus, delegated cgroup), and the
ZFS-only tests are listed as not run rather than skipped
(`tests/agents_branch_ci_contract.py`). Note also that
`platform_submodule_api_surface_stays_in_sync` can never pass inside platform CI,
which overlays a platform commit different from the parent's pins by design.

## Working a Failure to Root Cause

1. **Reproduce in isolation.** Narrow to the single failing test
   (`just test-rust-single <name>`, a single Playwright `--grep`, a single
   vitest file). For benchmark failures, especially `bench-nim`, first
   translate the observed failure into a small E2E sandbox or AgentHarborFS
   regression test before cycling on the full benchmark. Confirm the narrow
   case fails deterministically.
2. **Read the assertion and the spec.** Find what the test claims and check
   it against `specs/`. Decide: is the _test_ wrong (asserting something the
   spec doesn't require) or is the _product_ wrong (violating the spec)? Fix
   whichever is actually wrong. If the test is wrong, the corrected assertion
   must still be grounded in the spec, not in current output.
3. **Distinguish flake from defect.** Re-run a few times. A genuine flake
   (ordering, timing, port collision) is a harness bug to fix —
   see [how-to-solve-test-concurrency-issues.md](./how-to-solve-test-concurrency-issues.md)
   — not a reason to retry until green.
4. **Fix the cause, re-run the narrow case, then re-run the whole suite** to
   confirm no regression elsewhere.
5. **Publish every confirmed improvement immediately** (see
   [Publishing Confirmed Improvements](#publishing-confirmed-improvements)).
   As soon as the status quo is verified to be better — some previously
   failing tests now pass, and no new regressions were introduced — commit
   the fix and push it to the branch you are stabilizing. Do this
   incrementally, after each confirmed step, not only at the very end.
6. **Never** resolve a failure by skipping, ignoring, loosening, or deleting.

## Publishing Confirmed Improvements

Fixing tests is incremental. Every time you confirm the status quo has
genuinely improved — **one or more previously failing tests now pass _and_ no
new regressions were introduced** — treat that as a checkpoint to publish, not
a private milestone to sit on. Don't batch a day's worth of fixes into a single
end-of-session push: other agents stabilizing the same state build on what you
push, and they can only see it once it is on the remote.

Where the fix goes is set by the promotion workflow,
[How To Promote `agents` to `dev`](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/how-to-promote-agents-to-dev.md).
In short:

- **Stabilizing `agents` for promotion** (the usual case for this guide): work
  on the open `agents-to-dev-<YYYY-MM-DD>` branch. Find it, or create it from
  the tip of `agents`, **before any other work** (Step 1 of the promotion
  guide). Commit each confirmed fix there and push it. Pushes to it run no CI.
  Never rebase or force-push it.
- **A fix outside a promotion** lands on `agents` by a fast-forward push, after
  the local gates pass. **No CI runs on `agents`**, by push or by pull request
  (operator decision 2026-09-29, metacraft-dev-guidelines
  `policies/branching-policy.md`, "`agents` Has No CI: Local Gates Only";
  pinned by `tests/agents_branch_ci_contract.py`). The local gates are the
  only check before the promotion PR: run the suites your change touches,
  including `just test-ah-cli-integration-linux` and, on a host with the
  sandbox capabilities, `just test-sandboxed-session-suites-linux`, before you
  push. `ci.yml` can still be dispatched by hand on `agents`
  (`workflow_dispatch`) when a local run is not possible; the full `ci.yml`,
  `nix-ci.yml` and `durable-ha-ci.yml` run on the promotion PR into `dev` and
  in the merge queue.
- **Never push to `dev`, `stable` or `main`.** They are pull-request-only. `dev`
  receives the single promotion pull request from the stabilization branch,
  opened once the whole [Definition of Done](#definition-of-done) holds, and
  landed as a merge commit. An urgent single fix uses the promotion guide's
  hotfix approach instead.

The procedure for each improvement:

1. **Confirm the improvement.** Re-run the narrow case and the relevant suite.
   Compare the skip report (`.ci-skipped-tests/`) before and after to prove you
   added no skips. Only proceed once "more passing, nothing newly broken" is
   established — never push to make a _suspected_ improvement disappear.
2. **Commit the fix** with a root-cause explanation in the message.
3. **Push it to the stabilization branch** (`git push origin "$B"`). Pushing is
   the reproducibility boundary: the pre-push hook checks that sibling repos are
   clean and published and that the workspace lock is current. Resolve those
   gates honestly rather than bypassing them; never use `--no-verify`.

If the branch moved under you, merge the remote tip in (`git merge
origin/"$B"`) rather than rebasing. If `dev` moved, merge `origin/dev` into the
stabilization branch; that does not restart the stabilization. Merging `agents`
in again does, so do it only when a fix that landed there is indispensable.

### If the fix touches `platform/`

A fix that spans both repos has a mandatory landing **order**, because the
parent can only pin a platform commit that is already published:

1. Commit inside `platform/` on the platform's own `agents-to-dev-<date>`
   stabilization branch (the platform repository has an `agents` branch and
   follows the same promotion workflow; a single urgent fix uses a hotfix
   branch instead), and push it. The platform's pull request into its `dev`
   runs its CI — including `parent-consumer-tests`, which is what proves your
   platform change does not break this repo.
2. Land that pull request with a merge commit.
3. In the parent, bump **both** pins to the merged tip
   (see [the gitlink/flake-input invariant](#the-gitlink-and-the-flake-input-are-two-pins-of-the-same-thing)),
   re-run `just check-workspace-dep-alignment` and the
   `platform_submodule_api_surface` test, then commit and publish as above.

#### When the two `agents` branches depend on each other

The platform's `agents` branch and this repository's can depend on each other:
a platform change may use a crate API that so far exists only on this
repository's `agents`, while this repository's `agents` pins the platform's
`agents` work. Neither promotion pull request can then pass against the other
repository's `dev`. Promote the two together:

1. **Use the same branch name in both repositories.** Create the platform's
   `agents-to-dev-<date>` with the same find-or-create step, on the same day.
2. **Stabilize them as a pair.** Pin this repository to the platform
   stabilization tip, moving the gitlink, `flake.lock` and the identity
   oracles together (below), so the pair is tested exactly as it will land.
3. **Open the platform's promotion pull request first.** Platform CI tests a
   pull request whose head is `agents-to-dev-*` against this repository's
   branch of the same name when one exists (the `Resolve parent ref` steps in
   `platform/.github/workflows/ci.yml`), instead of this repository's `dev`,
   which lacks the other half of the change.
4. **After it lands, pin its merge commit** on platform `dev`. Because the
   input follows `ref=dev`, `nix flake update platform` resolves it. Re-run
   the pin checks, push, and open this repository's promotion pull request.
5. **After both land**, merge `dev` back into `agents` in both repositories.

Between steps 4 and 5 this repository's `dev` still pins the platform commit it
pinned before, so it keeps working; platform `dev` is the half that waits. If
this repository's promotion fails there, fix it forward on its
`agents-to-dev-<date>` branch and land it; do not revert platform `dev`. Until
it lands, promote nothing else into platform `dev`: its CI would test against
this repository's `dev`, which lacks the API the landed half uses.

A platform stabilization tip is not the tip of platform `dev`, so `nix flake
update platform` cannot lock it. Take the values from `nix flake prefetch
--json github:agent-harbor/platform/<rev>` instead: copy `locked.rev`,
`hash` (as `narHash`) and `locked.lastModified` into the `platform` node of
`flake.lock`, and leave its `original` (`ref = dev`) alone. The identity
oracles that move with every pin are `PLATFORM_REV`, `PLATFORM_NAR` and
`PLATFORM_LAST_MODIFIED` in `tests/nix_flake_output_contract.py` and
`tests/ah_migrate_reproducibility_contract.py`, `EXPECTED_PLATFORM_REV` and
the locked identity in `tests/devops_modules_ci_contract.py`, and the
reviewed commit, NAR and `lastModified` in
`milestones/Org-Team.milestones.org`. Verify with
`just test-nix-flake-output-contract`,
`just test-ah-migrate-reproducibility-contract`,
`just test-devops-modules-ci-contract`, `just check-workspace-dep-alignment`
and the `platform_submodule_api_surface` test.

Do not pin the parent to an unmerged branch commit: a squash or merge rewrites
the SHA and you will have to redo it. And do not leave the submodule checked out
on a feature branch when you commit the parent — the gitlink records whatever
`HEAD` the submodule is at, so an unpublished commit gets recorded as the pin
and nobody else can fetch it. Check out the intended (published) revision in
`platform/` before staging.

## Definition of Done

- `prek run --all-files` exits clean **in both repos** — once at the monorepo
  root and once inside `platform/`, which has its own config because the
  parent's run cannot see a submodule's files.
- `just test-rust` is green **in both legs** — this workspace and the commercial
  platform workspace — with no newly-skipped tests (compare the
  `.ci-skipped-tests/` report before and after — your change must not add
  skips). A platform leg that skipped its `*_pg` suites for want of a
  `DATABASE_URL` is not green; it is untested.
- `just check-workspace-dep-alignment` passes, and if the `platform/` pin moved,
  the gitlink and `flake.lock` moved together and
  `ah-rest-server::platform_submodule_api_surface_stays_in_sync` passes.
- `just webui-test-unit`, `just webui-test-scenario`, and the E2E suite pass
  for product reasons (not via `continue-on-error`).
- `just webui-test-storybook` passes — it is the only suite that renders the
  shared package's published `dist` output, and it is a required CI job.
- `just electron-test-all` passes.
- `just bench-nim` builds and runs its workload to completion.
- Every fix has a root-cause explanation, and no assertion was weakened or
  disabled to get there.
- Every confirmed improvement was pushed to the stabilization branch as it
  landed (see [Publishing Confirmed Improvements](#publishing-confirmed-improvements)),
  and the branch reaches `dev` through one promotion pull request, landed as a
  merge commit.
- Any `platform/` change was merged into the platform repo's `dev` **first**,
  and the parent's pin points at a published commit — never at a local branch
  tip.

## Related Guides

- [how-to-fix-CI-issues.md](./how-to-fix-CI-issues.md)
- [how-to-fix-pre-commit-issues.md](./how-to-fix-pre-commit-issues.md)
- [how-to-skip-tests-in-CI.md](./how-to-skip-tests-in-CI.md) — when a skip is
  legitimately allowed (and why it isn't a fix for a real failure)
- [how-to-solve-test-concurrency-issues.md](./how-to-solve-test-concurrency-issues.md)
- [running-gui-tests.md](./running-gui-tests.md)
- [Designing-Automated-Tests.md](./Designing-Automated-Tests.md)
- [how-to-work-with-junit-output.md](./how-to-work-with-junit-output.md)
