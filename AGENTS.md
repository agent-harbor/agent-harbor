# Command index

Top-level `ah` subcommands relevant to agent-driven work:

- `ah task` — launch a task with an agent; manages branch, recording, sandbox.
- `ah ask` — long-running AI queries; `--deep-research` for deep research.
- `ah plan` — generate a milestone file for a goal. Defaults to the
  iterative discovery → draft → review → fix loop (`--iterations=auto`);
  pass `--iterations=1` for the legacy single-pass mode, or `--review`
  to run the standalone review pass over an existing milestone file.
  See [specs/Iterative-Planning.md](specs/Iterative-Planning.md).
- `ah research` — feature-discovery research; produces feature catalog.
- `ah spec` — spec generation from a description plus features.
- `ah implement` — execute a `.milestones.org` file end-to-end.
- `ah review` — run code-review agents over a diff. This repository's review
  instructions live in `.ah/ah-lib-overlay`, which `ah review` uses only when
  named: run `ah --ah-lib-overlay .ah/ah-lib-overlay review …`, or set
  `[ah-lib] overlay-path` to its absolute path in your user configuration.
- `ah branch` — create / enter / list / delete filesystem branches.
- `ah claude`, `ah codex`, `ah goose`, `ah grok`, `ah minimax-code`, `ah muse`, `ah opencode`,
  `ah zcode` —
  launch a coding agent with AHR session recording enabled.
- `ah tui` — open the dashboard TUI.

# Using Agent Harbor agentically

When the operator **explicitly asks** for Agent Harbor's own CLI to be used for a
task — "use agent harbor for this", "run it through `ah`", "spawn an AH session" —
read [`ah-lib/skills/Agentic-Development-With-Agent-Harbor.md`](ah-lib/skills/Agentic-Development-With-Agent-Harbor.md)
for the interface, and
[`docs/contributors/how-to-drive-agent-harbor-agentically.md`](docs/contributors/how-to-drive-agent-harbor-agentically.md)
for what additionally applies in this repository. Do not reach for it unprompted:
driving a task through `ah` costs more than doing the work directly, and whether
that buys something is the operator's call.

Whenever you do use it, three norms apply. Issues are expected, and the bar is
**confusion, not a crash** — any sub-par agentic UX experience is filed as an
issue. A confirmed issue becomes a minimized integration test before it becomes a
fix. That test is then proven by reverting the fix and watching it fail. The
how-to has the detail and the rationale.

# Testing your changes

**On native Windows, invoke `just` directly.** Recipes already use `repro exec`
to enter the development environment declared in `repro.nim`; `env.ps1` has
been retired. Do not override Just's shell or wrap it manually. Do not route
ordinary Windows builds or tests through WSL. Use WSL
only for explicitly Linux/WSL behavior or a Nix-only operation.
Git Bash must precede System32's WSL `bash` launcher on `PATH` so Repro's
`bash` entrypoint selects the native shell.

`repro.nim` requires **reprobuild >= 0.1.4**, because it imports catalog
packages (`prek`, `jq`, `shfmt`, `taplo`, `wix`, `postgresql`,
`neovim`, `mingw_gcc`, the `piper`/`whisper` voices, the `electron_builder_*`
set and others — 22 in total) that 0.1.3 and earlier do not provide under
those names. Native Windows recipes use whatever `repro` is on your `PATH`, so
an older one fails at _parse_ time with a message that names only the first
missing import and never mentions versions at all. (The Nix dev shell pins its
own `repro` at the organisation's Reprobuild pin, metacraft-github-actions
`pins/reprobuild.json`, which the Reprobuild project materializer's tests use;
it needs 0.2.13 or newer.)

```text
repro.nim(88, 33) Error: cannot open file: repro_dsl_stdlib/packages/prek
```

That is a stale `repro`, not a broken checkout. Check with `repro --version`
and update it before filing anything against `repro.nim`.

> [!CAUTION]
> **Do not run `just test-all` as a reflex on the host.** It chains broad
> Rust, WebUI, Electron, and benchmark work and is rarely the right first
> diagnostic command. Use focused `just test-*` targets while iterating.

**Which tests to run while developing.** The complete suite is large: about
24,500 tests, which took close to 4 hours on an M4 Mac in October 2026. Do not
run it (`just test-rust`, `just test-all`) while implementing a feature,
fixing an issue, or reviewing either. Complete runs happen when `agents` is
promoted to `dev`, and failures found there are fixed forward (see
metacraft-dev-guidelines/policies/branching-policy.md § Test Scope). Instead,
run:

- the tests your change adds, and any tests a milestone names as required;
- the package tests of each crate you changed (`just test-rust-package
<crate>`), plus the e2e or integration targets that drive the changed paths.

A reviewer checks that this selection fits the change and that it passes; it
does not rerun the complete suite or build a baseline tree. A failure in code
the change does not touch is not a blocker. The tests here run through `cargo
nextest`, not `repro test`, so no recorded history says whether a failure
predates your change. If a failing test in the code you touched might already
have been failing, run just that test on `origin/agents` with
`just test-rust-package-focused <crate> <test_filter>`.

- For the Rust workspace baseline: `just test-rust`. This runs **two**
  workspaces: this one, and the commercial platform workspace in the
  `platform/` submodule (which is a separate Cargo workspace, invisible to
  `--workspace`). The platform leg runs against an ephemeral Postgres so the
  forced-RLS `*_pg` suites actually execute instead of skipping. Skip it with
  `AH_SKIP_PLATFORM_TESTS=1`, or run it alone with `just test-platform`.
  Passing extra args to `just test-rust` skips the platform leg — narrow the
  platform side with `just test-platform <args>` instead.
- For a single crate: `just test-rust-package <name>`. Routes to whichever
  of the two workspaces owns `<name>`.
- For a single test whose crate you know (the normal case while iterating or
  reviewing): `just test-rust-package-focused <crate> <test_filter>`
  (equivalently `cargo nextest run -p <crate> --profile single <test_filter>`
  inside the dev shell). It builds and runs only that crate, so it finishes in
  seconds to minutes. It skips the global helper-binary pre-build; if the test
  spawns repo helper binaries from `target/debug`, use
  `just test-rust-package <crate> <test_filter>` instead.
- `just test-rust-single test_name` searches by name across the whole
  workspace (and falls through to the platform workspace when nothing here
  matches). It passes `--workspace` to `cargo nextest`, which compiles and
  enumerates every workspace test binary (~1,500; ~35 minutes per invocation
  on macOS). Use it only when you do not know which crate owns the test.
  Given `-p <crate>` it drops `--workspace` (cargo would otherwise ignore the
  `-p` and still build every member) and does not fall through, but it still
  pre-builds the helper binaries: for a known crate use
  `just test-rust-package-focused`.
- Use `just test-in-vm` when specifically validating the VM isolation
  harness, reproducing VM-only behavior, or when a host-side run needs
  guest isolation for a known reason.
- Lint the codebase with `just lint-rust`. Don't disable lints just to
  make the linter happy. ALWAYS try to fix the code first.
- Clippy runs at three scopes. The pre-commit `clippy` hook lints only the
  workspace packages the staged paths belong to, plus every package that
  compiles them through `#[path]`/`include!`, plus every workspace package
  that depends on those (`scripts/hooks/clippy-scope.py`). It lints the whole
  workspace instead when a staged path affects every crate (the root
  `Cargo.toml`, `.cargo/config*`, `clippy.toml`, `rust-toolchain*`,
  `scripts/rustc-workspace-wrapper.sh`, the selector itself) or is a Rust
  source no package owns. A staged `Cargo.lock` selects only the members whose
  locked dependency graph reaches an entry the commit adds, removes or changes
  (plus their dependents), and the whole workspace when that diff cannot be
  computed (no `HEAD` lock, a lock the index does not change or the working
  tree holds differently, a parse error, a lock `version` change, a changed
  entry no member reaches). A source of a crate outside the workspace
  (`vendor/`, patched in by path) selects the members whose locked graph
  reaches it, and nothing when no member compiles it. A selection of half the
  members clippy lints or more lints the whole workspace. The pre-push `clippy-workspace`
  hook and CI lint the whole workspace (a push of a branch registered with the
  landing queue lints nothing: see "Landing on `agents`" below), so a green
  commit can still be refused at push; fix the lint, do not skip the hook. A push that changes no file a
  crate compiles (`.rs`, Cargo files, or a non-Rust file a crate includes or
  its build script reads) lints nothing; any other lints the whole
  workspace, which on a warm target directory re-checks only the crates
  whose files changed on disk (after a rebase, ours too). A push the remote branch already moved past fails in
  seconds, before the lint (`remote-tip-current`): fetch, rebase, push
  again. A push retried after losing the race reuses the earlier pass
  (`scripts/hooks/clippy-push-gate.py`): the same tree lints nothing, and so
  does a merge or rebase onto the new remote tip without hand edits whose
  incoming change reaches no crate. Every push prints the decision and the
  lint's duration (`clippy-push-gate-report`). Details:
  `docs/contributors/how-to-fix-pre-commit-issues.md`.
  Both hooks run cargo without the command-trace shim in `LD_PRELOAD` or
  `DYLD_INSERT_LIBRARIES`, a stopgap against a cargo that hangs under the
  0.6.16 shim, until the fleet pin carries 6b0c64351b and 27b83fd013.
- Once tests and lints pass, run the single cross-platform hook configuration
  inside the development environment (`repro exec -- prek run --files ...` on
  Windows), including every changed and untracked file in the explicit list.
  This checkout does not currently define a `just prek-changed` recipe.
- When you rebase a branch or merge `origin/agents` into it, follow
  `docs/contributors/how-to-rebase-branches-and-resolve-conflicts.md`; in
  particular re-sync the `platform` submodule afterwards, or `cargo --locked`
  and the pre-push gate refuse the tree.

## Landing on `agents`

**The landing queue is switched off** (since 2026-12-20). Until this section
says that it runs again, everybody pushes to `agents` directly
(metacraft-dev-guidelines `policies/branching-policy.md`): fetch, rebase onto
`origin/agents`, run `git push origin HEAD:agents`, let the full pre-push gate
finish (never `--no-verify`), and start again when another push was faster.
Don't register branches, and don't enable or start the queue's service. Skip
what follows about registered branches and the running queue, except "A new
clone or sibling workspace": without its hooks a push runs no checks.

Two ways, chosen per branch. The policy is metacraft-dev-guidelines
`policies/agents-landing-queue.md`. What the local gates may run, and what
they leave to the queue, is [specs/Agents-Branch-Gates.md](specs/Agents-Branch-Gates.md)
(the gates on `agents` are light; a push is judged by its own change, so
the `agents` commits a branch merged after a landing trigger no musl build
and no workspace lint).

- **Registered branch (the landing queue).** Your launcher or manager ran
  `python3 scripts/land_queue.py register --branch <b> --session <handle> --hub macbook-2012 [--manager <handle>]`.
  Notices go to the handle's first word, verbatim, through the hub, which
  resolves a session's full Name as `ah session show --server <hub> <handle>`
  prints it (`<host>:<window>` for a fleet session) or its session id, never
  a bare `<window>@<manager>`. Registering checks each handle that way and
  refuses one the hub does not know, except a tmux window on the registering
  host with no hub session behind it, which only the queue's `--remote-notify`
  route reaches (it warns). With no hub named it refuses; `--unverified`
  skips the check. A manager handle gets a copy of any notice the session
  certainly missed, or that stayed in its composer, not submitted, after the queue
  pressed Enter on its pane (up to three times).
  A notice is one line. It goes first to the handle's window through
  `fleet-campaign send`, which submits it and confirms that. `ah` (the
  host's daemon, or the hub) is tried only when that typed nothing, and the
  composer is read afterwards. A longer notice, such as a bounce with its
  diagnostics, is kept in a file on the gate host. Its line ends
  `Full notice: <gate host>:<path>`.
  You `git push origin <b>`, which runs only the changed-file checks, never the
  whole-workspace lint. The push reads the registration from the record store
  above the checkout, or above its main checkout for a `git worktree add`
  elsewhere; with neither, it stops before the lint and asks you to name one
  (`AH_LANDING_STORE=<path>`, or `AH_LANDING_STORE=none` for an unregistered
  branch, which is then linted whole).
  **A new clone or sibling workspace** needs these before its first push:
  - `repro hooks ensure --vcs .` in the checkout. A fresh `git clone` has
    only git's sample hooks, so a push from it runs **no** pre-push check at
    all, and says nothing (roster's `b44489f034`, 2026-11-26).
  - a `reprobuild-llm-agent-packages` checkout beside it (a clone, or a
    worktree of the one you have). `repro.nim` imports it by relative path and
    `repro.lock` does not pin it, so without it no dev shell starts.
  - initialised submodules (`git submodule update --init`). The pre-push
    `check-added-large-files` hook checks `public-repo/api/openapi.json`
    against the `dump_openapi` example. It skips that when the schema is the
    one `origin/agents` or `origin/dev` holds, so fetch them first. When the
    schema differs, it runs cargo, which fails with "failed to load manifest"
    while submodules are missing, and otherwise builds a ~1.6 GB target on
    your host: point `CARGO_TARGET_DIR` at a shared one, or delete `target/`
    after the push.

  A commit pushed from a sibling workspace on another host leaves this
  host's post-commit draft lock record (`locks/<project>/<repo>/<sha>.toml`)
  untracked in this host's store, where the other host's published record
  then lands. `land_queue.py`'s store refresh deletes such a draft when it
  is identical to the published record, and moves one that differs into
  `$(git -C .repro/records rev-parse --git-path land-queue-displaced-drafts)`,
  naming it. A plain `git pull` in the store still stops on it ("untracked
  working tree files would be overwritten"): run `land_queue.py status`
  instead, or move the draft aside yourself.

  `register` warns when the checkout it runs in lacks the hook or the sibling; it registers
  anyway, since a manager may register from a checkout other than the
  session's. Each push of a registered branch asks the queue to land
  that tip, so push work in progress to an unregistered `<b>-wip` instead (it
  is gated like any unregistered push).

  **Bind before register** (the unbound landing of 2026-12-12: a pushed, unbound
  tip registered in the transition landed unreviewed at once). `register`
  reads the branch's tip on the remote (`--checkout <dir>`, default the
  current directory; `--remote <name>`, default `origin`) and refuses it,
  whatever the queue's review mode, unless a review binds exactly that tip
  (and its reviewer is none of the new session, manager and registrant); a
  branch not on the remote is refused too. So: push work in progress to an
  unregistered `<b>-wip`; push `<b>` when it is ready; have it reviewed with
  `python3 scripts/land_queue.py review --branch <b> --sha <tip> --reviewer <handle>`,
  which for an unregistered branch writes a "pending" record (bound, not
  registered; never landed); then `register`, which keeps that binding.
  `register --allow-unbound` registers anyway: it is logged and recorded
  (`registered_unbound_by`/`_at`/`_tip`), and `land-status` shows it. A
  binding by the new session, manager or registrant binds nothing, even
  then; it stays only as a kept guard.
  A review of a closed or expired branch by its own session, manager or
  registrant is refused, and a review never erases an earlier binding (it
  becomes the kept guard). The queue enforces this too, from a cutoff the
  operator chooses (a deploy choice): with
  `run --enforce-unbound-since <UTC time>` (or `all`), an unbound
  registration written since then lands
  only when registered with `--allow-unbound`, and only at the recorded tip;
  any other tip waits for a review (`land-status` shows the cutoff). Older
  registrations land as before; without the flag nothing is enforced by the
  queue. A binding by the registration's own principals counts as none
  there. Rollout: deploy on bare-004 together with this landing;
  `scripts/land-queue.service` passes
  `--enforce-unbound-since 2026-12-15T05:00:00Z`, and the template unit
  (`land-queue@.service`) takes it in `LAND_QUEUE_FLAGS`. Existing unbound
  registrations that must stop are bound or expired first. When
  `--no-require-review` is removed from the unit (due 2027-01-08),
  everything is enforced; `run` warns if it is still given then.

  **Reviewed sha** (☐ Proposed (2026-12-11; SEC-491, SEC-492, SEC-493);
  [specs/Agents-Branch-Gates.md](specs/Agents-Branch-Gates.md), "The landing
  queue's trust boundary"). The queue lands a registered branch only at the
  commit a reviewer bound, before the review expires (24 h by default, 72 h
  at most). After reviewing the pushed tip, a reviewer whose handle is none
  of the session's, its manager's and its registrant's (`register --as`, by
  default the manager), that is another manager or landing-mgr, runs
  `python3 scripts/land_queue.py review --branch <b> --sha <full sha> --reviewer <their handle>`. A tip no review names waits: it is
  neither merged nor bounced, the session is told once (with that command),
  `just land-status` lists it as "waiting for a review", and each later push
  needs a new review. When this is deployed, every existing registration
  has no review and stops landing until one is bound
  (`land_queue.py registrations --stale` lists them); the operator can run
  the queue with `--no-require-review` meanwhile, which it logs and
  `land-status` shows as "REVIEW NOT REQUIRED". Deploy precondition:
  `core.hooksPath` is unset for the queue's user on the gate host, global
  configuration (home-manager) included, else every gate push is refused;
  and its git is 2.40 or newer. Registering a branch another session holds,
  or replacing its manager, is refused unless `--takeover` is given, which
  the record keeps; a takeover or a manager change drops the review.
  `agents`, `dev`, `main`, `master`, `stable`, `live` and `release/*` are
  never registered. The read-only audit
  `python3 scripts/land_queue.py registrations [--stale] [--json] [--state-dir <queue state>]`
  lists the active registrations and
  their reviews without changing anything; `--expire <b>...` and
  `--expire-stale --yes` expire them, recording who did. The queue merges it into `agents` with
  other branches (up to 4), gates the merged tree once with the full pre-push
  gate, and pushes `agents`. Rules:
  - Only fast-forward your branch: no rebase, no force push (R1).
  - After a landing, merge `origin/agents` into your branch before your next
    push (R2).
  - A first landing needs a base under 24 h old (R3).
  - One branch lands at most once per branch interval. It is normally zero; when the
    queue falls behind it raises the interval, so a later push of your branch
    waits and lands together with the pushes after it. It is deferred, not bounced.
  - A landing comes back to your session as a notice naming the `agents`
    commit, your merge and the gate time; merge `origin/agents` before your
    next push, as it reminds you.
  - A conflict or a red gate comes back to your session as a bounce message.
    Fix it on your branch, merge `origin/agents` if asked, and push again.
  - `just land-status --branch <b>` shows the last landing and the bounces.
  - While the landing mode is `queue`, never push `agents` yourself: the
    `landing-queue-check` hook refuses it.

- **Unregistered branch (direct push, today's flow).** Push to `agents`
  (`git push origin HEAD:agents`). The full pre-push gate runs on your host. A
  push the remote moved past fails in seconds; fetch, rebase or merge, and push
  again. While the landing queue gates, it holds `agents` (at most 30
  minutes) and a direct push fails in seconds with "the landing queue is
  landing on agents; retry in N min": wait, and push again.

The queue runs as a service on the gate host (`scripts/land_queue.py run`, unit
`scripts/land-queue.service`). Its tests are `just test-land-queue`.

It is a **user** unit, `agent-harbor-land-queue.service` in the gate host
user's service manager, not a system unit. On the gate host check it with
`systemctl --user status agent-harbor-land-queue.service` and
`journalctl --user -u agent-harbor-land-queue.service`: the system-level
`systemctl is-active agent-harbor-land-queue` answers `inactive` while the
queue runs. From any host, `just land-status` (without `--branch`) prints the
queue's own health first, from the lease it publishes in the record store: the
gate host, the unit and the `systemctl` level that shows it, since when it
runs, its last heartbeat (`STALE` when the queue may be down), its depth and
the last landing.

The queue is a pilot (policy §8), switched off now (see the start of this
section). While it runs, treat odd behaviour as a possible queue bug, not as
noise. For example: a push that was
neither landed nor bounced within about 45 min (the pilot's target median); a
bounce whose reason does not match your change; `STALE` health; a landed
`agents` tip that does not build; a landing notice that never arrived.
Investigate read-only: `just land-status`, `just land-status --branch <b>`,
the journal on the gate host (`journalctl --user -u
agent-harbor-land-queue.service`) and `scripts/land_queue.py`. Never restart
or signal the service. Record an issue under `issues/`
(`issues/<date>-<slug>.org`, in the format of the others) with what you
observed, the commits and the times, and tell your coordinator.

## 🧪 Testing Tips

When the test suite fails and you want to test potential fixes, try running only the affected
tests first, one by one, scoped to their crate:

`just test-rust-package-focused <crate> test_name`

ALWAYS use the `just test-*` targets which are configured to run the tests in the correct nix dev shell with proper timeouts. `just test-rust` is the complete Rust baseline, run at promotion; while developing, use `just test-rust-package-focused`, `just test-rust-package`, or (only when the owning crate is unknown) the much slower `just test-rust-single`.

**The test snapshots daemon is selected only by tests.** The workspace-specific
snapshots daemon (`just start-ah-fs-snapshots-daemon`, socket
`/run/user/<uid>/agentharborfsd/agent-harbor-<hash>/`) is a test daemon that
serves only the ZFS test pool, and it must be used only when running the test
suite. The dev shell does not set `AH_DEV_MODE`, so every other `ah` you run in
it (an agent session, `ah branch create`, `ah branch exec`) reaches the
production daemon (`ah print-socket-path` shows which). Every test entry point
selects the test daemon itself: `scripts/run-test-suite.sh` (all `just test-*`
recipes), the nextest resource-guard setup script (any `cargo nextest run`),
`dev-bin/cargo` (an admitted `cargo test`), and the test-daemon and harness
scripts. A new way of running tests must do the same;
`scripts/check_test_daemon_selection.py` enforces it
(`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Development Mode").
`ah` itself never runs a checkout's daemon start script: a daemon it cannot
reach is reported, and the only start it performs (dev mode, opted in with
`AH_FS_SNAPSHOTS_DAEMON_DEV_AUTOSTART=1`) runs the root-owned starter
`just enable-agent-iteration-on-daemon` installs (same section).

After test failures, use `just test-results-output <test_name>` to retrieve captured failure output from the JUnit XML report. Run `just test-results` for a summary, or `just test-results-failures` for all failure logs at once.

### AgentHarborFS POSIX Conformance Testing (pjdfstest)

When modifying the AgentHarborFS FUSE implementation, consider running the pjdfstest suite for
comprehensive POSIX filesystem conformance testing. This third-party test suite requires
sudo and is not part of the regular `just test-rust` run:

```bash
# Run the full pjdfstest suite (requires sudo)
just test-pjdfstest-suite
```

See `docs/PJDFSTest-Guide.md` for detailed usage instructions including running individual
test categories and debugging failing tests

## Managing dependencies

The development environment of this project is managed in a nix flake at the root of the repo.
Run `repro allow` to authorize the flake environment loaded by the repro shell hook.
The `just` command runner is configured to automatically execute all commands in the Nix dev shell.
Python packages are typically added to the Nix flake.
Node.js packages are managed with yarn in PnP mode. One exception is the Playwright package, for which we manage the browsers through the nix flake.
Rust packages are managed with Cargo, while Rust itself is pinned in the nix flake.
Feel free to add any additional software that is needed for the project goals by expanding the nix flake.
After adding new dependencies, always make sure that you are adding a recent version. You can run `just outdated` to search for outdated packages.
When you are facing issues with a dependency, make sure to study its implementation files that you can find in the local nix store, the local cargo cache, the local yarn cache, etc.

## Code quality guidelines

- ALWAYS strive to achieve high code quality.
- ALWAYS write secure code.
- ALWAYS make sure the code is well tested and edge cases are covered. Design the code for testability and be extremely thorough.
- ALWAYS write defensive code and make sure all potential errors are handled.
- ALWAYS strive to write highly reusable code with routines that have high fan in and low fan out.
- ALWAYS keep the code DRY.
- ALWAYS research the problem domain and the tech stack being used to ensure you are following the best practices.
- Aim for low coupling and high cohesion. Encapsulate and hide implementation details.
- When creating executable, ALWAYS make sure the functionality can also be used as a library.
  To achieve this, avoid global variables, raise/return errors instead of terminating the program, and think whether the use case of the library requires more control over logging
  and metrics from the application that integrates the library.

## Code commenting guidelines

- Document public APIs and complex modules using standard code documentation conventions.
- Comment the intention behind you code extensively. Omit comments only for very obvious
  facts that almost any developer would know.
- Maintain the comments together with the code to keep them meaningful and current.
- When the code is based on specific formats, standards or well-specified behavior of
  other software, always make sure to include relevant links (URLs) that provide the
  necessary technical details.

### Test writing guidelines

- Each test MUST create a unique log file capturing its full output.
- On success: tests print minimal output to keep logs out of AI context windows.
- On failure: the test runner prints the path and file size of the relevant log(s) so developers (or agents) can open them directly without flooding the console or context.
- Rationale: preserves context-budget for AI tools by avoiding large inline logs, while retaining full fidelity in files.
- Every bug/regression/issue fix MUST ship with at least one automated regression test in the same change.
- NEVER cheat with the tested assertions in order to satisfy a specified Verification requirement (e.g. one from an Org milestone plan)
- ALWAYS prefer creating automated tests instead of managing multiple client and server processes interactively.

## Writing git commit messages

- You MUST use multiline git commit messages using heredoc syntax.
- Use the conventional commits style for the first line of the commit message.
- The body states what changed and, when it is not obvious, why. It names the tests
  that verify the change in one line, and adds references, breaking changes,
  follow-ups or revert notes when they apply. It leaves out process narrative:
  review rounds, retries, and which session or host made the change. The full rule
  is metacraft-dev-guidelines/agents/shared-agent-instructions.md § Git Commit Messages.
