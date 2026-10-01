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
- `ah review` — run code-review agents over a diff.
- `ah branch` — create / enter / list / delete filesystem branches.
- `ah claude`, `ah codex`, `ah goose`, `ah grok`, `ah opencode` — launch a
  coding agent with AHR session recording enabled.
- `ah tui` — open the dashboard TUI.

# Using Agent Harbor agentically

When the operator **explicitly asks** for Agent Harbor's agentic CLI interface to
be used for a task — "use agent harbor for this", "run it through the `ah` CLI",
"spawn an AH session" — read the skill
[`ah-lib/skills/Agentic-Development-With-Agent-Harbor.md`](ah-lib/skills/Agentic-Development-With-Agent-Harbor.md)
and follow it. That skill is the interface guide and is written to be distributed
to any project; this section is what additionally applies **here**, because here
you are also the one who fixes what you find.

Do not reach for it unprompted. Driving a task through `ah` costs more than doing
the work directly, and whether that cost buys something — isolation, parallelism,
another operating system, a durable recording — is the operator's call.

## Expect to find problems, and file them

This interface is new and under-exercised. **Issues are expected**, and surfacing
them is part of the task rather than a distraction from it.

The bar is lower than "a crash": *any situation in which you ended up confused is
a sub-par agentic UX experience, and is to be filed as an issue.* If output was
literally accurate and you still drew a confident wrong conclusion from it, that is
a defect. If you could not tell a slow session from a stuck one, if a command's
name suggested something it does not do, if you had to read source to learn what a
flag means — file it.

Follow [`ah-lib/guides/Recording-Issues.md`](ah-lib/guides/Recording-Issues.md).
Two rules carry most of the weight:

1. **Ground the expectation in the specs**, quoting the contradicted passage
   *verbatim*. Do not invent a section heading to cite — if what you need is body
   text, quote the body text and say so. If no spec covers the case, say the spec is
   incomplete and argue why it should cover it; that is a legitimate issue.
2. **Report what you measured, not what you inferred** — commands run, output
   received, ids and shas. An issue whose evidence is a guess costs the next reader
   the time to establish that the guess was wrong.

Before filing, confirm the mechanism is really broken. Two things that look like
defects and are not: a monitor exiting when a session reaches a terminal status
(correct — it has nothing left to report), and a slow detector that has not fired
at a threshold boundary (wait one poll interval).

## Confirmed issues become minimized tests, proven by mutation

A confirmed issue becomes a test before it becomes a fix:

1. **Replicate it as a minimized integration test** — the smallest test that fails
   for the stated reason, exercising the real path rather than a mock of it.
2. **Prove the test by mutation.** Revert the fix, watch the test fail, restore the
   fix. This is not ceremony: two fixes in this repository shipped with tests that
   passed without exercising what they claimed, and both were caught only here. A
   test you have not seen fail is a test whose meaning you do not know.
3. **Never weaken an assertion to make a suite green.** If a test now fails, either
   the behaviour regressed or the test was wrong — decide which, and say which.

A test run whose summary line you have not seen has not passed. An exit code from a
pipeline whose filter matched nothing is not a result.

## Debugging your sessions in this repository

The skill covers `ah session report`, `logs`, `timeline`, the `.ahr` recordings and
`AH_LOG_LEVEL`. What is specific to working on Agent Harbor itself:

- **Every command needs the dev shell.** Prefix with `direnv exec .` or `cargo` is
  simply missing and Postgres-backed suites silently skip.
- **Instrumented local builds** are how you see inside a failing session:
  `direnv exec . cargo build -p ah-cli`, then run that binary against a real
  branch with `AH_LOG_LEVEL=debug`. Debug level is where provider selection,
  snapshot timings (`duration_ms`), notification routing and recipient resolution
  are explained.
- **Do not run concurrent cargo builds.** `.envrc` exports `CARGO_TARGET_DIR`, so a
  per-invocation override is silently replaced and parallel builds corrupt test
  binaries.
- **Filesystem providers are served by a daemon.** If branch creation fails with a
  provider error, check that the snapshots daemon is running and that your checkout
  can reach its socket (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`) before suspecting the
  provider.
- **Verifying that an agent is alive is error-prone.** `pgrep -f <pattern>` matches
  the shell running it, so it reports dead processes as alive; capture `$!` and use
  `ps -p`, or bracket a character in the pattern. `/proc/<pid>/io` on a dead pid
  reads as zero activity, which looks exactly like a wedged process. Prefer the
  product's own log line over inferring from the process table.

Gaps already tracked in
[`milestones/2026-10-01-agentic-ux-improvements.milestones.org`](milestones/2026-10-01-agentic-ux-improvements.milestones.org)
are not new issues — the skill lists them. Anything else is.

# Testing your changes

**On native Windows, invoke `just` directly.** Recipes already use `repro exec`
to enter the development environment declared in `repro.nim`; `env.ps1` has
been retired. Do not override Just's shell or wrap it manually. Do not route
ordinary Windows builds or tests through WSL. Use WSL
only for explicitly Linux/WSL behavior or a Nix-only operation.
Git Bash must precede System32's WSL `bash` launcher on `PATH` so Repro's
`bash` entrypoint selects the native shell.

> [!CAUTION]
> **Do not run `just test-all` as a reflex on the host.** It chains broad
> Rust, WebUI, Electron, and benchmark work and is rarely the right first
> diagnostic command. Start Rust triage with `just test-rust`, then use
> focused `just test-*` targets while iterating.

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
- For a single test by name: `just test-rust-single test_name`. Falls through
  to the platform workspace when the name matches nothing here.
- Use `just test-in-vm` when specifically validating the VM isolation
  harness, reproducing VM-only behavior, or when a host-side run needs
  guest isolation for a known reason.
- Lint the codebase with `just lint-rust`. Don't disable lints just to
  make the linter happy. ALWAYS try to fix the code first.
- Once tests and lints pass, run the single cross-platform hook configuration
  inside the development environment (`repro exec -- prek run --files ...` on
  Windows), including every changed and untracked file in the explicit list.
  This checkout does not currently define a `just prek-changed` recipe.

## 🧪 Testing Tips

When the test suite fails and you want to test potential fixes, try running only the affected
tests firsts, one by one:

`just test-rust-single test_name`

ALWAYS use the `just test-*` targets which are configured to run the tests in the correct nix dev shell with proper timeouts. Use `just test-rust` for the Rust workspace baseline, then narrow with `just test-rust-single` or `just test-rust-package`.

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
- NEVER cheat with the tested assertions in order to satisfy a specified Verification requirement (e.g. one from a .status.md file)
- ALWAYS prefer creating automated tests instead of managing multiple client and server processes interactively.

## Writing git commit messages

- You MUST use multiline git commit messages using heredoc syntax.
- Use the conventional commits style for the first line of the commit message.
- Use the summary section of your final response as the remaining lines in the commit message.
