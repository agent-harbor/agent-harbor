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
first and follow it. It covers the branch → empty session → `ah session prompt`
loop, executor discovery, monitoring without polling, and how to debug a session
from its logs, recordings and locally instrumented builds.

Do not reach for it unprompted. Driving a task through `ah` costs more than doing
the work directly, and it is the operator's call whether that cost buys something
— isolation, parallelism, another operating system, a durable recording.

Three obligations come with using it, and they are the reason this paragraph is in
AGENTS.md rather than only in the skill:

1. **Expect to find problems, and file them.** This interface is new and
   under-exercised. The bar for an issue is not a crash: *any situation in which
   you ended up confused is a UX defect*. Accurate output that led you to a
   confident wrong conclusion counts. Follow
   [`ah-lib/guides/Recording-Issues.md`](ah-lib/guides/Recording-Issues.md), ground
   the expectation in a verbatim spec quote, and report what you measured rather
   than what you inferred. If no spec covers the case, say the spec is incomplete
   and argue why it should.
2. **Replicate a confirmed issue as a minimized integration test**, exercising the
   real path rather than a mock of it, before fixing it.
3. **Prove the test with a mutation.** Revert the fix, watch the test fail, restore
   the fix. A test you have not seen fail is a test whose meaning you do not know,
   and two fixes in this repository shipped with tests that passed without
   exercising what they claimed.

Gaps that are already tracked in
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
