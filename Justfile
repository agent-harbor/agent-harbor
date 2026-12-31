#
# Nix Dev Shell Policy (reproducibility)
# -------------------------------------
# When running inside the Nix dev shell (environment variable `IN_NIX_SHELL` is set),
# Just tasks and helper scripts MUST NOT use fallbacks such as `npx`, brew installs,
# network downloads, or any ad-hoc tool bootstrap. If a required command is missing
# in that context, the correct fix is to add it to `flake.nix` (devShell.buildInputs)
# and re-enter the shell, not to fall back. Outside of the Nix shell, tasks may use
# best-effort fallbacks for convenience, but scripts should gate them like:
#   if [ -n "$IN_NIX_SHELL" ]; then echo "missing <tool>; fix flake.nix" >&2; exit 127; fi
# This keeps `nix develop` fully reproducible and prevents hidden network variability.

root-dir := justfile_directory()

# Ensure flake-related experimental features are available regardless of how
# Nix was installed (classic vs Determinate installer).
#
# AH_NIX_ARGS adds global nix options. The Linux arm64 release jobs set it to
# `--max-jobs 1 --cores 1` (see their `env:` in release.yml): their guests have
# 4 vCPUs and ~12 GB of RAM, and the release Rust build peaks at 15.7 GiB with
# four rustc at once (one crate alone needs 10.1 GiB), so the kernel OOM killer
# took `nix` in release dry run 43771904139 (exit 137).
nix := "nix --extra-experimental-features 'nix-command flakes' " + env("AH_NIX_ARGS", "")

set shell := ["./scripts/nix-env.sh", "-c"]
# Windows recipes run inside the Reprobuild dev environment, which provisions
# the toolchain from `repro.nim` rather than from a hand-maintained install
# root. `repro exec` activates it and hands the recipe to bash, matching what
# `scripts/nix-env.sh` does for the POSIX shells above, so a recipe body is
# the same shell language on every platform.
#
# This replaced `./env.ps1`. See milestones/Reprobuild-Dev-Environment.milestones.org.
set windows-shell := ["repro", "exec", "--", "bash", "-euo", "pipefail", "-c"]

# Forwarding a recipe's variadic `*args`
# ---------------------------------------
# `{{args}}` is NOT a safe way to pass a recipe's arguments on: `just` joins
# them with spaces and splices the result into the recipe line as raw text, so
# the shell re-parses whatever the caller had quoted. A nextest filter such as
# `just test-rust-package-focused ah-cli -E 'test(a) | test(b)'` became a pipe
# into a command named `test(b)` (or a syntax error), not one `-E` value.
#
# Recipes that forward `*args` therefore take `[positional-arguments]` and
# pass `"$@"` (or `"${@:N}"` past their named parameters) to the command they
# run. When the command is a `bash -c` STRING, the arguments go into the string
# itself rather than after it as that shell's `"$@"`, so the whole cargo
# command is one string that reads as it runs (scripts/run-test-suite.sh once
# extracted that string and `eval`ed it to pre-build outside a memory cgroup,
# where "$@" would have meant its own arguments). Such recipes append
# `"$({{quote-args}})"` to the string instead (after `shift N;` inside the substitution to drop named
# parameters). It prints every positional argument re-quoted with `printf %q`,
# whose output is valid bash input, each preceded by one space, and prints
# nothing at all when there are none, so a bare run gains no `''` argument.
# https://just.systems/man/en/positional-arguments.html
# https://www.gnu.org/software/bash/manual/html_node/Bash-Builtins.html#index-printf
#
# scripts/test_just_variadic_args.py runs each of these recipes against
# recording stand-ins and fails if a multi-word argument reaches the final
# command as anything but one word.
quote-args := 'for a in "$@"; do printf " %q" "$a"; done'

# RunQuota bridges: put the heavy command under a lease from the host's shared
# CPU and memory budget (reprobuild docs/user-guide/runquota-in-justfiles.md).
# `{{rqj}}` serves a GNU make jobserver of the granted width (cargo and the
# rustc it starts follow it); `{{rq-webui}}` runs Playwright with
# RUNQUOTA_RUN_WIDTH, which webui/e2e-tests/playwright.config.ts caps its
# workers by. scripts/runquota-bridge.sh probes for the verb and runs the
# command unchanged where RunQuota is not available, so no recipe needs a
# fallback. It is a script rather than a backtick probe because `just`
# evaluates every variable up front, and this Justfile's shell enters the dev
# environment.
#
#   RQ unset   the bridge (auto)
#   RQ=        off: every bridged command runs without a lease
#   RQ="..."   any other value is the prefix, e.g. RQ="runquota jobserver --width 4 --"
#
# Put it after any `VAR=value` words, in front of the program
# (`VAR=1 {{rqj}} cargo build`), and once per command chain: a bridge nested
# inside another asks the host's ledger again and can queue behind its own
# parent. Test runs do not use these: scripts/run-test-suite.sh takes its own
# `jobserver` lease for every nextest recipe. tests/runquota_bridge_test.py
# (`just test-runquota-bridge`) checks the recipes that carry them.
rqj := env_var_or_default("RQ", '"' + justfile_directory() + '/scripts/runquota-bridge.sh" jobserver --')
rq-webui := env_var_or_default("RQ", '"' + justfile_directory() + '/scripts/runquota-bridge.sh" run --width 1:2 --')

# Define REPOMIX_OUT_DIR with a default value
REPOMIX_OUT_DIR := env('REPOMIX_OUT_DIR', 'repomix')
# Cargo build output dir. The devshell relocates this per-worktree (out of the
# tree) via CARGO_TARGET_DIR; fall back to the in-tree `target` when unset.
target_dir := env('CARGO_TARGET_DIR', 'target')

# whisper.cpp's ggml (statically linked into the Windows `ah.exe` through the
# `voice` feature) compiles for the BUILD machine's CPU by default: its CMake
# turns GGML_NATIVE on whenever it is not cross-compiling and SOURCE_DATE_EPOCH
# is unset, and on MSVC/clang-cl native mode enables /arch:AVX2. The shipped
# binary then dies with STATUS_ILLEGAL_INSTRUCTION, before printing anything,
# on any CPU without AVX2/BMI2 -- including the eph-win-x64-release runner, where
# the release check "Verify Windows ah.exe serves the embedded WebUI" failed for
# v0.6.5-v0.6.7 (resolved issue issues/2026-10-11-windows-ah-exe-dies-with-illegal-instruction-on-cpus-without-bmi2.org, in git history).
# Turning GGML_NATIVE off is not enough on x86: ggml then defaults SSE4.2, AVX,
# AVX2, BMI2, FMA and F16C to ON (its INS_ENB rule), so each of those above the
# portable baseline is switched off explicitly. SSE4.2 stays: every CPU
# Windows 11 runs on has it. whisper-rs-sys forwards every GGML_* environment
# variable to the CMake configure step (its build.rs), which is how these
# reach ggml. https://github.com/ggml-org/whisper.cpp/blob/master/ggml/CMakeLists.txt
ggml-portable-env-x64 := "GGML_NATIVE=OFF GGML_AVX=OFF GGML_AVX2=OFF GGML_BMI2=OFF GGML_FMA=OFF GGML_F16C=OFF"
ggml-portable-env-arm64 := "GGML_NATIVE=OFF"
PRECOMMIT_CMD := "prek"
# One hook configuration, every platform. The Windows-specific reduced config
# existed because the DIY toolchain could not run most of the gate there; the
# Reprobuild dev environment provisions the same tools on all three, and the
# full gate now passes on Windows.
PRECOMMIT_CONFIG := ""

# Per-platform AgentHarborFS provider list passed to `bench/ah_bench.py --fs`.
# The CLI flag accepts both the canonical `agentharborfs-fuse` cross-platform
# name and the `agentharborfs-winfsp` Windows-friendly alias (see
# `ah sandbox --help` and `crates/ah-cli/src/sandbox.rs` for the
# decoder).  We emit the Windows alias on Windows so bench reports
# name the transport users actually see (WinFSP), and the canonical
# kernel-mount name everywhere else.
BENCH_FS_PROVIDERS := if os_family() == "windows" {
  "disable,agentharborfs-winfsp,agentharborfs-interpose"
} else {
  "disable,agentharborfs-fuse,agentharborfs-interpose"
}

# macOS Code Signing Variables
# ----------------------------
# Sourced from ~/.config/agent-harbor-dev/env or .env (project-local).
# Run `just user-setup` to auto-detect values. See env.sample for docs.

# SHA-1 fingerprint of the developer's Apple Development certificate.
# No default — must be set per developer via `just user-setup` or manually.
CODESIGN_IDENTITY := env('CODESIGN_IDENTITY', '')

# CI-only: Path to the build keychain containing the signing certificate.
# When set, the signing recipes unlock this keychain and add it to the
# search list before calling codesign. This is necessary because the
# keychain search list may not persist across shell invocations on
# self-hosted nix-darwin CI runners.
CODESIGN_KEYCHAIN := env('CODESIGN_KEYCHAIN', '')
CODESIGN_KEYCHAIN_PASSWORD := env('CODESIGN_KEYCHAIN_PASSWORD', '')

# CI-only: Set to "1" to skip code signing in build recipes. Used on CI
# where signing is handled separately via rcodesign (which signs directly
# from PKCS12 files without needing the macOS keychain).
SKIP_CODESIGN := env('SKIP_CODESIGN', '')

# Apple Developer Team ID (shared across team)
APPLE_DEVELOPMENT_TEAM := env('APPLE_DEVELOPMENT_TEAM', '22N368X833')

# Code sign identity string for xcodebuild (the certificate type name, not the SHA-1)
APPLE_CODE_SIGN_IDENTITY := env('APPLE_CODE_SIGN_IDENTITY', 'Apple Development')

# Provisioning profile specifier for manual signing
APPLE_PROVISIONING_PROFILE := env('APPLE_PROVISIONING_PROFILE', 'Agent_Harbor_Development')
APPLE_FSKIT_PROVISIONING_PROFILE := env('APPLE_FSKIT_PROVISIONING_PROFILE', 'AgentHarborFS_Provisioning_Profile')

# Cargo Build Variables
#
# These variables define cargo build flags for individual components and combined builds.
# The goal is to allow parallel cargo builds by consolidating multiple build commands
# into a single cargo invocation, which leverages cargo's internal parallelism instead
# of relying on just's sequential target execution.
#
# Individual component variables allow for selective builds, while the combined
# CARGO_BUILD_RUST_TEST_BINARIES enables building all test binaries in parallel.
#
# WARNING: Do NOT use --bin or --bins flags in these variables!
# These flags are GLOBAL target filters in cargo. When variables are concatenated
# into CARGO_BUILD_RUST_TEST_BINARIES, any --bin flags will cause cargo to ONLY
# build binary targets, skipping all library targets (including cdylib shims).
# Always use just `-p <package>` and let cargo build all targets from each package.
CARGO_BUILD_SBX_HELPER := "-p sbx-helper"
CARGO_BUILD_AGENTHARBORFS_DAEMON := "-p agentharborfs-daemon"
CARGO_BUILD_AGENTHARBORFS_INTERPOSE_TEST := "-p agentharborfs-e2e-tests"
# The WinFSP adapter host. The `agentharborfs` shared filesystem e2e suite spawns
# this binary to mount AgentHarborFS on Windows; it must be built before the tests
# run, otherwise the `Transport::WinFsp` cases skip for lack of a host.
CARGO_BUILD_AGENTHARBORFS_WINFSP_HOST := "-p agentharborfs-winfsp-host"
CARGO_BUILD_DEBUGGING_ENFORCEMENT := "-p debugging-enforcement"
CARGO_BUILD_TUI_TESTING := "-p tui-testing"
CARGO_BUILD_AGENT_ACTIVITY_INTEGRATION := "-p agent-activity-integration"
CARGO_BUILD_AGENTHARBORFS_INTERPOSE_SHIM := "-p agentharborfs-interpose-shim"
# `ah-sandbox-interpose-shim` is the injected DLL and
# `ah-sandbox-windows-e2e-tests` carries the `sandbox_test_helper` binary.
# Both are loaded/spawned by the Windows sandbox e2e tests at runtime, so
# they must exist on disk before the suite starts — the tests never build.
CARGO_BUILD_AH_SANDBOX_INTERPOSE_SHIM := "-p ah-sandbox-interpose-shim"
CARGO_BUILD_AH_SANDBOX_WINDOWS_E2E := "-p ah-sandbox-windows-e2e-tests"
CARGO_BUILD_E2E_CALL_REAL_SHIM := "-p e2e-call-real-shim"
CARGO_BUILD_E2E_SHIM_A := "-p e2e-shim-a"
CARGO_BUILD_E2E_SHIM_B := "-p e2e-shim-b"
CARGO_BUILD_E2E_STACKABLE_HOOKS_B := "-p e2e-stackable-hooks-b"
CARGO_BUILD_E2E_STACKABLE_HOOKS := "-p e2e-stackable-hooks"
CARGO_BUILD_E2E_AUTO_PROPAGATION_SHIM := "-p e2e-auto-propagation-shim"
CARGO_BUILD_AH_COMMAND_TRACE_SHIM := "-p ah-command-trace-shim"
# The `auto_background` takeover transport (Agent Notification Channel M11
# phase 2b). The recorder runs an agent's commands under this binary, which it
# looks for beside its own executable, and the live tests
# (`ah-cli --test live_anti_halting_record`, `ah-agents`'s real-transport
# tests, `ah-command-relay`'s own) need it on disk: `ah-cli` and `ah-agents`
# depend on the crate as a LIBRARY, which does not produce
# `target/debug/ah-command-relay`.
CARGO_BUILD_AH_COMMAND_RELAY := "-p ah-command-relay"
# The command-trace e2e tests spawn this package's own helper binaries
# (`agent_faux`, `fork_writer`, `mixed_output`) from the build directory. A
# `--workspace` nextest run happens to build them as a side effect; naming the
# package here makes `build-rust-test-binaries` sufficient on its own, so a
# narrowed run does not have to rediscover them.
CARGO_BUILD_AH_COMMAND_TRACE_E2E := "-p ah-command-trace-e2e-tests"
# The CLI parity tests (`*_parity_test.rs`) exec these standalone daemons and
# CLIs from `target/debug` to diff their `--help` against `ah`'s subcommands.
# Nothing else in the test build depends on their BINARIES — `ah-cli` depends on
# the crates as libraries, which does not produce `target/debug/<name>.exe` — so
# after a `cargo clean` the parity tests failed with
# `failed to execute ah-followerd --help: NotFound`. That reads as a product
# regression rather than a missing artifact. Naming them here makes
# `build-rust-test-binaries` sufficient on its own, same rationale as the
# command-trace helpers above.
CARGO_BUILD_PARITY_BINARIES := "-p ah-followerd -p ah-fleetctl -p ah-access-pointd"
# `ah-cli`'s sudo-broker tests (`sudo_broker_arming.rs`) run the real
# `ah-sudo-broker` binary from `target/debug`. `ah-cli` uses the crate only as a
# library, which does not produce that binary, so `just test-rust-package
# ah-cli` failed with "ah-sudo-broker binary not found ... build it first" while
# a `--workspace` run passed by accident. Unix-only, like the tests.
CARGO_BUILD_AH_SUDO_BROKER := "-p ah-sudo-broker"
# `llm-api-proxy`'s M20 broker-process test
# (`t_m20_credential_broker_process.rs`) runs `ah-credential-broker`'s
# `ah-credential-broker-isolation-probe` binary from `target/debug`.
# `llm-api-proxy` uses that crate only as a library, which does not produce
# the binary, so `just test-rust-package llm-api-proxy` failed with "the M18
# isolation probe must be built alongside this test". Same gap and fix as
# `ah-sudo-broker` above; Unix-only, like the crate and the test.
CARGO_BUILD_AH_CREDENTIAL_BROKER := "-p ah-credential-broker"
CARGO_BUILD_CGROUP_ENFORCEMENT_TESTS := "-p cgroup-enforcement-tests"
CARGO_BUILD_CGROUP_ENFORCEMENT_TESTS_PLATFORM := if os() == "linux" { CARGO_BUILD_CGROUP_ENFORCEMENT_TESTS } else { "" }
CARGO_BUILD_OVERLAY_ENFORCEMENT_TESTS := "-p overlay-enforcement-tests"
# `network_test_orchestrator` and its peers. `test_network_enforcement_e2e`
# in tests/sandbox-integration is `cfg(target_os = "linux")` and execs the
# orchestrator by path, so the workspace run has to build it; without this it
# fails with "network_test_orchestrator not found ... build it with `just
# build-sandbox-isolation-tests`", which is a build-wiring gap, not a defect
# in the test. Network namespaces are Linux-only, so gate it like
# CARGO_BUILD_CGROUP_ENFORCEMENT_TESTS.
CARGO_BUILD_NETWORK_ENFORCEMENT_TESTS := "-p network-enforcement-tests"
CARGO_BUILD_NETWORK_ENFORCEMENT_TESTS_PLATFORM := if os() == "linux" { CARGO_BUILD_NETWORK_ENFORCEMENT_TESTS } else { "" }
CARGO_BUILD_MOCK_TUI_DASHBOARD := "-p mock-tui-dashboard"
CARGO_BUILD_MOCK_SESSION_VIEWER := "-p mock-session-viewer"
CARGO_BUILD_LLM_API_PROXY := "-p llm-api-proxy"
# `mock-agent` is invoked directly from `target/debug` by integration tests
# (e.g. crates/ah-cli/tests/acp_models_merge.rs and tests/e2e-tests/...).
# It must therefore be present on disk before any test in the suite starts.
CARGO_BUILD_MOCK_AGENT := "-p mock-agent"
# The Claude sandbox matrix launches this package's UID-check shim from
# `target/debug`; nextest builds the test harness under `target/debug/deps`
# but does not materialize the standalone binary at the path the E2E cells use.
CARGO_BUILD_AGENT_MATRIX_SANDBOX_MODES := "-p agent-matrix-sandbox-modes"
# The Extras E2E tests spawn `extensions_fixture_mcp` from the `ah-agents` package.
# Build it before nextest starts so no test launches Cargo while the workspace
# is already saturated by concurrent test processes.
CARGO_BUILD_AH_AGENTS := "-p ah-agents"
CARGO_BUILD_AH_FLEETCTL := "-p ah-fleetctl"
CARGO_BUILD_AH_FOLLOWERD := "-p ah-followerd"
CARGO_BUILD_AH_ACCESS_POINTD := "-p ah-access-pointd"
CARGO_BUILD_AH_FS_SNAPSHOTS_DAEMON := "-p ah-fs-snapshots-daemon"
# The anti-halting hang fixtures (`hang_stdin_block`, `hang_deadlock`, ...) are
# spawned by path from `target/debug` by the ah-hang-diag classifier/engine
# tests and the ah-command-trace-server monitor tests. A missing fixture fails
# those tests (they must not skip), so the package has to be built before
# nextest starts.
CARGO_BUILD_HANG_DIAG_FIXTURES := "-p ah-hang-diag-fixtures"
# The stuck-command scenario fixtures (`stuck_stdin`, `stuck_deadlock`, ...),
# spawned by path from `target/debug` by the two stuck-command suites
# (`tests/e2e-tests/acp-client-runs-scenario/tests/stuck_command_scenarios.rs`
# and `tests/agent-matrix/stuck-commands`), which drive them through a real
# `ah agent record` session. Same rationale as the hang fixtures above: a
# missing fixture must fail those tests, not make them skip.
CARGO_BUILD_STUCK_BINARIES := "-p stuck-binaries"
# The remote-session daemon bin is deployed+launched by the SSH-remote loopback
# tests (ah-remote-session, ah-cli), so it must be freshly built for them.
CARGO_BUILD_AH_REMOTE_SESSION_DAEMON := "-p ah-remote-session-daemon"
# `account-limits-test-support` (crates/ah-cli/Cargo.toml): the test `ah` is
# built as `cargo test -p ah-cli` builds it, so its daemon account limits
# collectors never call a real provider (Account Limits AL25).
CARGO_BUILD_AH_CLI := "-p ah-cli --features ah-cli/account-limits-test-support,ah-cli/attach-tui-seam"
# The built-in SaaS connector server, which ah-cli's approved-call executor
# test (`connector_builtin_approved_call`) runs beside the test `ah`, as every
# distribution ships it (operator decision S). Built without its test-only
# `test-hooks` feature, like a packaged build.
CARGO_BUILD_AH_MCP_CONNECTOR := "-p ah-mcp-connector"
# The standalone plain Git project materializer and its fault-injecting
# fixture are spawned by the ah-cli and ah-git-materializer WA2 tests, and the
# conformance runner of ah-project-materializer by the ah-git-materializer ones.
# (`ah` serves the same adapter itself as its built-in `plain-git`.) The
# Reprobuild materializer (WA2b) is a standalone executable only: the
# ah-reprobuild-materializer tests spawn it, and the ah-rest-server workspace
# feed test registers it as the server's materializer for a workspace.
CARGO_BUILD_AH_GIT_MATERIALIZER := "-p ah-git-materializer -p ah-reprobuild-materializer -p ah-project-materializer"
CARGO_BUILD_FS_SNAPSHOTS_HARNESS := "-p fs-snapshots-test-harness"
CARGO_BUILD_AGENTHARBORFS_FUSE_HOST := "--package agentharborfs-fuse-host --features fuse"
CARGO_RELEASE_BUILD_AGENTHARBORFS_FUSE_STRESS := "--package agentharborfs-fuse-stress --release"

# Combined cargo flags for test binaries
# This concatenation expresses dependencies between named sets of binaries
CARGO_BUILD_RUST_TEST_BINARIES := \
  CARGO_BUILD_FS_SNAPSHOTS_HARNESS + " " + \
  CARGO_BUILD_SBX_HELPER + " " + \
  CARGO_BUILD_AGENTHARBORFS_DAEMON + " " + \
  CARGO_BUILD_AH_FS_SNAPSHOTS_DAEMON + " " + \
  CARGO_BUILD_HANG_DIAG_FIXTURES + " " + \
  CARGO_BUILD_STUCK_BINARIES + " " + \
  CARGO_BUILD_AGENTHARBORFS_INTERPOSE_TEST + " " + \
  CARGO_BUILD_DEBUGGING_ENFORCEMENT + " " + \
  CARGO_BUILD_TUI_TESTING + " " + \
  CARGO_BUILD_AGENT_ACTIVITY_INTEGRATION + " " + \
  CARGO_BUILD_AGENTHARBORFS_INTERPOSE_SHIM + " " + \
  CARGO_BUILD_E2E_CALL_REAL_SHIM + " " + \
  CARGO_BUILD_E2E_SHIM_A + " " + \
  CARGO_BUILD_E2E_SHIM_B + " " + \
  CARGO_BUILD_E2E_AUTO_PROPAGATION_SHIM + " " + \
  CARGO_BUILD_E2E_STACKABLE_HOOKS + " " + \
  CARGO_BUILD_E2E_STACKABLE_HOOKS_B + " " + \
  CARGO_BUILD_AH_COMMAND_TRACE_SHIM + " " + \
  CARGO_BUILD_AH_COMMAND_RELAY + " " + \
  CARGO_BUILD_AH_COMMAND_TRACE_E2E + " " + \
  CARGO_BUILD_AH_FLEETCTL + " " + \
  CARGO_BUILD_AH_FOLLOWERD + " " + \
  CARGO_BUILD_AH_ACCESS_POINTD + " " + \
  CARGO_BUILD_AH_CLI + " " + \
  CARGO_BUILD_AH_MCP_CONNECTOR + " " + \
  CARGO_BUILD_AH_GIT_MATERIALIZER + " " + \
  CARGO_BUILD_CGROUP_ENFORCEMENT_TESTS_PLATFORM + " " + \
  CARGO_BUILD_OVERLAY_ENFORCEMENT_TESTS + " " + \
  CARGO_BUILD_NETWORK_ENFORCEMENT_TESTS_PLATFORM + " " + \
  CARGO_BUILD_MOCK_TUI_DASHBOARD + " " + \
  CARGO_BUILD_MOCK_SESSION_VIEWER + " " + \
  CARGO_BUILD_MOCK_AGENT + " " + \
  CARGO_BUILD_AGENT_MATRIX_SANDBOX_MODES + " " + \
  CARGO_BUILD_AH_AGENTS + " " + \
  CARGO_BUILD_LLM_API_PROXY + " " + \
  CARGO_BUILD_PARITY_BINARIES + " " + \
  CARGO_BUILD_AH_SUDO_BROKER + " " + \
  CARGO_BUILD_AH_CREDENTIAL_BROKER + " " + \
  CARGO_BUILD_AH_REMOTE_SESSION_DAEMON

# Windows builds the AgentHarborFS test surface that applies there: the WinFSP
# adapter host (mounts AgentHarborFS via WinFSP) plus the interpose test crate.
# FUSE-only hosts are still excluded — FUSE is Linux/macOS-only.
CARGO_BUILD_RUST_TEST_BINARIES_WINDOWS := \
  CARGO_BUILD_FS_SNAPSHOTS_HARNESS + " " + \
  CARGO_BUILD_SBX_HELPER + " " + \
  CARGO_BUILD_AGENT_ACTIVITY_INTEGRATION + " " + \
  CARGO_BUILD_AGENTHARBORFS_DAEMON + " " + \
  CARGO_BUILD_AGENTHARBORFS_INTERPOSE_TEST + " " + \
  CARGO_BUILD_AGENTHARBORFS_WINFSP_HOST + " " + \
  CARGO_BUILD_AGENTHARBORFS_INTERPOSE_SHIM + " " + \
  CARGO_BUILD_AH_SANDBOX_INTERPOSE_SHIM + " " + \
  CARGO_BUILD_AH_SANDBOX_WINDOWS_E2E + " " + \
  CARGO_BUILD_E2E_CALL_REAL_SHIM + " " + \
  CARGO_BUILD_E2E_SHIM_A + " " + \
  CARGO_BUILD_E2E_SHIM_B + " " + \
  CARGO_BUILD_AH_COMMAND_TRACE_SHIM + " " + \
  CARGO_BUILD_AH_COMMAND_RELAY + " " + \
  CARGO_BUILD_AH_COMMAND_TRACE_E2E + " " + \
  CARGO_BUILD_AH_CLI + " " + \
  CARGO_BUILD_AH_MCP_CONNECTOR + " " + \
  CARGO_BUILD_AH_GIT_MATERIALIZER + " " + \
  CARGO_BUILD_MOCK_AGENT + " " + \
  CARGO_BUILD_AH_AGENTS + " " + \
  CARGO_BUILD_PARITY_BINARIES + " " + \
  CARGO_BUILD_LLM_API_PROXY

# Windows test exclusions:
# - unified-e2e requires Mutagen and full E2E infrastructure not yet available on Windows.
#
# ah-mux-ah is NOT excluded: although its PTY backend (fork/openpty/ioctl) is
# Unix-only, that code is already behind `#[cfg(unix)]` with `#[cfg(not(unix))]`
# stubs, and its 31 unit tests exercise only the platform-agnostic layout,
# tab, render, and vt100 terminal-state logic.
RUST_TEST_EXCLUDES_WINDOWS := \
  "--exclude unified-e2e " + \
  "--exclude cgroup-enforcement-tests"

# macOS FUSE package exclusions
# These packages depend on the `fuser` crate which requires macFUSE (an external dependency).
# macFUSE must be installed separately from https://osxfuse.github.io/ or via Homebrew.
# If macFUSE is installed, these packages can be tested individually with:
#   cargo nextest run -p agentharborfs-fuse
# IMPORTANT: agentharborfs-fuse-host must be excluded to prevent nextest from recompiling it
# without the `fuse` feature, which would overwrite the binary built by build-fuse-test-binaries.
RUST_TEST_EXCLUDES_MACOS := \
  "--exclude agentharborfs-fuse " + \
  "--exclude agentharborfs-fuse-host " + \
  "--exclude agentharborfs-fuse-stress --exclude loop-driver-poc --exclude ah-fs-snapshots " + \
  "--exclude cgroup-enforcement-tests"

# Linux FUSE package exclusions
# agentharborfs-fuse-host must be excluded to prevent nextest from recompiling it without
# the `fuse` feature, which would overwrite the binary built by build-fuse-test-binaries.
RUST_TEST_EXCLUDES_LINUX := \
  "--exclude agentharborfs-fuse-host"

# Limit parallel build jobs on Windows to avoid rustc/LLVM OOM.
# Large test binaries (acp-client-runs-scenario, ah-rest-server) can each
# consume several GB during compilation/linking with MSVC, so serialise
# rustc processes to stay within memory budget.
CARGO_BUILD_JOBS := if os_family() == "windows" { "-j 1" } else { "" }

# For nextest, -j means --test-threads (test parallelism), NOT build jobs.
# Use --build-jobs to serialise compilation while keeping tests concurrent.
NEXTEST_BUILD_JOBS := if os_family() == "windows" { "--build-jobs 1" } else { "" }

# Reduce debug info in test builds to lower linker memory and disk usage.
# Full debug info (level 2) makes large test binaries several GiB larger and
# exhausts disk on full-suite runs. Tests do not depend on DWARF debug info, so
# default to level 0 while allowing developers to override it when debugging.
#
# CARGO_INCREMENTAL=0 is here for the same reason, and applies only to cargo
# invocations made through these recipes — a bare `cargo build`/`cargo check`
# in the dev shell still gets incremental compilation. A suite run is a
# one-shot build whose incremental cache is written and then never read again,
# so the cache is pure cost. Measured on the relocated target root when this was
# written (2026-09-13, macOS/aarch64): `debug/incremental` held 64 GB across
# 2937 crate directories and 3785 session directories, inside a 301 GB target
# root. `debug/deps` is larger still at 230 GB, but those are the actual build
# outputs; incremental is the largest category that buys nothing for the
# workload that writes it.
#
# Toggling this does NOT invalidate existing artifacts — Cargo excludes
# `-C incremental` from its fingerprints — so it costs no rebuild either way.
# Verified rather than assumed: eight consecutive `cargo build -p
# cargo-test-catalog` runs alternating CARGO_INCREMENTAL=0 and =1 recompiled
# nothing in either direction.
#
# Both are overridden together, because AH_CARGO_DEBUG_ENV replaces the whole
# string rather than appending to it:
#   AH_CARGO_DEBUG_ENV='CARGO_PROFILE_DEV_DEBUG=2 CARGO_INCREMENTAL=1' just test-rust-single foo
CARGO_DEBUG_ENV := env('AH_CARGO_DEBUG_ENV', 'CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0')

CARGO_BUILD_RUST_TEST_BINARIES_PLATFORM := if os_family() == "windows" { CARGO_BUILD_RUST_TEST_BINARIES_WINDOWS } else { CARGO_BUILD_RUST_TEST_BINARIES }
RUST_TEST_EXCLUDES_PLATFORM := if os_family() == "windows" { RUST_TEST_EXCLUDES_WINDOWS } else if os() == "macos" { RUST_TEST_EXCLUDES_MACOS } else { RUST_TEST_EXCLUDES_LINUX }
RUST_TEST_SELECTOR_WINDOWS := "--workspace"
RUST_TEST_SELECTOR_PLATFORM := if os_family() == "windows" { RUST_TEST_SELECTOR_WINDOWS } else { "--workspace" }

# ── Commercial platform (`platform/` submodule) Rust workspace ─────────────
# NOTE ON NAMING: the `*_PLATFORM` variables ABOVE mean *operating system*
# platform (linux/macos/windows). The `commercial-*` variables below mean the
# `platform/` git submodule — the private commercial workspace. Unrelated
# concepts that unfortunately share a word; do not merge them.
#
# `platform/` is a SEPARATE Cargo workspace with its own Cargo.lock, so
# `cargo nextest run --workspace` from here never runs its tests even though
# this workspace compiles its crates as cross-workspace `path` dependencies
# (crates/ah-cli, crates/ah-m0-hosted-cell-check, crates/ah-m16-redteam-check,
# crates/ah-rest-server — the complete path-based list, measured with
# `grep -rn --include=Cargo.toml` over `crates/` for the relative prefix into
# the submodule; a sweep over crate NAMES under-counts it).
# Reaching those tests requires a second nextest invocation over its manifest,
# which is what the `test-platform*` recipes below do.
commercial-manifest := justfile_directory() / "platform" / "Cargo.toml"
commercial-nextest-config := justfile_directory() / ".config" / "nextest-platform.toml"

# `--lib` explicitly selects library targets even when a manifest declares
# `test = false`. The static command-trace shim is a cdylib with a constructor,
# not a Rust test harness; nextest must not execute it during test discovery.
RUST_TEST_UNIT_EXCLUDES := "--exclude ah-command-trace-shim-static"

# The generic PR baseline intentionally excludes tests that spawn separately
# built product binaries or require host services. Some of those suites live in
# library modules, so Cargo's --lib target selector alone cannot distinguish
# them from hermetic unit tests. These packages and test families must run in
# capability-specific workflows; the generic PR gate makes no claim about them.
# `agentharborfs`'s `modes::fuse::tests::integration::*` mount a real FUSE
# filesystem through `agentharborfs-fuse-host`, which this gate deliberately
# builds WITHOUT `--features fuse` (see `build-rust-unit-test-binaries`). On a
# host where FUSE looks available they drove that FUSE-less host, which exits
# at once, and each timed out after 30 s; fs-tests.yml covers FUSE mounts.
# `ah-plugin-host`'s `process::tests::namespace::*` (the foreign-/proc test
# and the `hidepid` tests, which remount their own namespace's /proc) build
# user + PID + mount namespaces and need unprivileged user namespaces, which
# the generic runners are not known to allow;
# `test-plugin-host-namespaces` runs them in the `sandbox-isolation` job, whose
# prerequisite check verifies them.
RUST_TEST_UNIT_FILTER := \
  "not (" + \
  "package(acp-client-runs-scenario) " + \
  "| package(agent-activity-integration) " + \
  "| package(agentharborfs-backstore-macos) " + \
  "| package(agentharborfs-daemon-backstore-integration) " + \
  "| package(agentharborfs-e2e-tests) " + \
  "| package(agentharborfs) & test(/^modes::fuse::tests::integration::/) " + \
  "| package(sandbox-core) " + \
  "| package(ah-agents) & test(/^acp_pool::tests::test_(create|get|multiple|remove)_sessions?$/) " + \
  "| package(ah-cli) & test(/cloud_coding::performance_tests::/) " + \
  "| package(ah-cli) & test(/task::tests::integration_/) " + \
  "| package(ah-cli) & test(use_cmd::desktop::script_runner::tests::desktop_script_defaults_to_root_app_for_tree_sessions) " + \
  "| package(ah-cli) & test(vm::recipe::tests::e2e_image_backed_starting_points_devcontainer) " + \
  "| package(ah-plugin-host) & test(/^process::tests::namespace::/) " + \
  "| package(ah-delegated-agent-session) & test(/^sandbox::linux_native_tests::/) " + \
  "| package(sandbox-integration)" + \
  ")"

# The `sandbox_repository_boundary` tests that need a ZFS pool and the
# ah-fs-snapshots daemon (`ah branch create --fs-snapshots zfs`, AH_TEST_ZFS=1).
# No hosted or ephemeral CI runner has either, so ci.yml's sandbox-isolation
# job excludes exactly these by name (`test-sandboxed-session-suites-linux`)
# and lists them as not run (`list-sandbox-repository-boundary-zfs-tests`);
# `test-sandbox-repository-boundary-zfs` runs them on a ZFS host. One list,
# used by all three, so the excluded and the listed sets cannot drift apart.
SANDBOX_REPOSITORY_BOUNDARY_ZFS_TESTS := "w6f_zfs_whole_workspace_is_writable|w6f_inherited_branch_cli_preserves_launch_cwd|w6g_member_created_branch_static_workspace_commits|w6g_member_create_exec_static_workspace_commits|w6h_saved_branch_survives_source_changes"

# IMPORTANT: Never use long scripts in Justfile recipes!
# Long scripts set a custom shell, overriding our nix-env.sh setting.
# Move complex scripts to the scripts/ folder instead.

# List all available Just tasks
default:
  @just --list

# Run the full set of checks and builds that CI executes across workflows
ci-all:
    just ci-lint
    just ci-build-devshell
    just ci-build-package
    just ci-test
    just ci-webui
    just ci-fuse-harness
    just ci-pjdfstest
    just ci-backstore-macos

# Diagnostic, on demand only: run the hooks under a tracked-file drift watcher.
#
# Use this when `prek run --all-files` reports
#
#     files were modified by this hook
#
# but names no file, and a re-run passes. prek's own `--show-diff-on-failure`
# cannot diagnose that: it runs `git diff` once, AFTER the whole run, so a
# write-then-restore prints nothing. The watcher polls prek's exact diff command
# while the run happens and lstat-sweeps the tracked set every second, so a
# transient write is caught in the act with a filename, a timestamp, and the
# processes that were alive at that instant.
#
# Output goes to `target/prek-watch/<timestamp>/` (gitignored): `watch.log`
# interleaves the hook output with DIFF/STAT records, and each drift transition
# also lands as a `drift-NNN.patch`. See the script's module docstring for how to
# read it -- the short version is "scroll up from a DIFF line to the nearest OUT
# line to learn which hook was running".
#
# Costs ~15% of one core and passes prek's exit code through unchanged. It is
# NOT part of `just ci-lint`; run it only when chasing this failure.
#
# Start from a clean tree: a dirty one still works (drift is a transition) but
# the watcher will say so, and prek's own detection is less trustworthy there.

# Run the prek hooks under the tracked-file drift watcher (diagnostic)
prek-watched *args:
    python3 scripts/watch-tracked-file-drift.py -- \
        {{PRECOMMIT_CMD}} {{PRECOMMIT_CONFIG}} run --all-files {{args}}

# Match the lint job in .github/workflows/ci.yml
ci-lint:
    yarn install
    SKIP=clippy {{PRECOMMIT_CMD}} {{PRECOMMIT_CONFIG}} run --all-files
    {{PRECOMMIT_CMD}} {{PRECOMMIT_CONFIG}} run --all-files --hook-stage pre-push clippy-workspace
    # Note: Test catalog linting requires nightly Rust for rustdoc JSON generation.
    # Run `just ci-lint-test-catalog` separately if you have nightly toolchain available.
    # This is intentionally not integrated into the main ci-lint to avoid CI failures
    # on systems without nightly Rust.

# Lint test documentation for best practices and consistency (CI target).
# Source-based discovery — no nightly Rust required.
ci-lint-test-catalog:
    just lint-test-catalog

# Build the dev shell cache the same way CI does
ci-build-devshell:
    system=$({{nix}} eval --impure --expr 'builtins.currentSystem' --raw)
    {{nix}} run nixpkgs#nix-fast-build -L -- --no-nom --skip-cached --flake .#devShells.${system}.default

# Build the main Agent Harbor package as in CI
ci-build-package:
    system=$({{nix}} eval --impure --expr 'builtins.currentSystem' --raw)
    {{nix}} run nixpkgs#nix-fast-build -L -- --no-nom --skip-cached --flake .#packages.${system}.default

# Reproduce the Rust test job from CI
ci-test:
    "{{root-dir}}/scripts/run-test-suite.sh" cargo test -p sandbox-fs
    just check
    just check-static-shim
    just build-sbx-helper-release
    just build-cgroup-tests
    just test-rust-verbose

# Mirror the WebUI job steps
ci-webui:
    yarn install
    just webui-lint
    just webui-type-check
    just webui-build
    just webui-build-mock

# Replicate the FUSE harness workflow (Linux only)
ci-fuse-harness:
    if [ "$(uname -s)" != "Linux" ]; then echo "Skipping FUSE harness: requires Linux"; exit 0; fi
    cargo build -p agentharborfs-fuse-host --features fuse
    cargo build -p agentharborfs-control-cli
    export SKIP_FUSE_BUILD=1 SKIP_CONTROL_CLI_BUILD=1
    just test-fuse-mount-cycle
    just test-fuse-mount-failures
    just test-fuse-mount-concurrent
    just test-fuse-basic-ops
    just test-fuse-negative-ops
    just test-fuse-overlay-ops
    just test-fuse-control-plane

# Replicate the pjdfstest workflow (Linux only)
ci-pjdfstest:
    if [ "$(uname -s)" != "Linux" ]; then echo "Skipping pjdfstest suite: requires Linux"; exit 0; fi
    just build-fuse-test-binaries
    SKIP_FUSE_BUILD=1 just test-pjdfstest-full

# Mirror the macOS backstore workflow (noop on non-macOS)
ci-backstore-macos:
    if [ "$(uname -s)" != "Darwin" ]; then echo "Skipping macOS backstore checks: requires macOS"; exit 0; fi
    just fmt-rust-check
    just lint-rust
    just check
    just test-rust-package-focused agentharborfs-backstore-macos

# Build the reusable Docker image used by the Home Manager switch-flow test.
prepare-nix-home-manager-switch-base:
    {{root-dir}}/tests/nix-home-manager-switch/prepare-base-image.sh

# Run the Docker-backed Home Manager N -> N+1 switch-flow integration test.
test-nix-home-manager-switch:
    {{root-dir}}/tests/nix-home-manager-switch/run-switch-test.sh

# The Home Manager module's activation step hands the user's daemon over on
# macOS as on Linux: it evaluates the module per platform and runs the
# generated step with stub `ah` and `nix-store`. Its declared enrollment
# (Self-Hosted-Fleet.md §3.2.1) writes the managed file and names it to the
# daemon and the session. No VM, no Docker.
test-nix-home-manager-module:
    {{root-dir}}/tests/nix-home-manager-module/activation-hands-over-on-every-platform.sh
    {{root-dir}}/tests/nix-home-manager-module/managed-config-declares-enrollment.sh

# Evaluation test of the NixOS user-daemon module's per-account declared
# enrollment (Self-Hosted-Fleet.md §3.2.1): managed files, lingering, the
# per-account environment file and the secret-path assertions. No VM.
test-user-daemon-module-nix:
    nix eval --impure --raw -f nix-shell-tests/user-daemon-accounts-module.nix

# Run the NixOS VM-backed N -> N+1 system switch-flow integration test.
test-nixos-system-switch:
    {{root-dir}}/tests/nix-nixos-system-switch/run-switch-test.sh

# NixOS VM test: a switch whose hand-over fails is recovered through the
# startup unit, or reported when no daemon serves, and never runs two daemons.
test-nixos-failed-handover:
    {{root-dir}}/tests/nix-nixos-system-switch/run-failed-handover-test.sh

# Self-Hosted-Fleet M3: NixOS VM test of the fleet-hub module and declarative
# executor enrollment, against the locally built `ah` (build it first).
test-nixos-fleet-hub:
    {{root-dir}}/tests/nix-nixos-fleet-hub/run-fleet-hub-test.sh

# The fleet hub's appliance mode (separate /var/lib/ah volume, first-boot
# bootstrap token, SQLite snapshots) booted in a NixOS VM against the local `ah`.
test-nixos-fleet-hub-volume:
    {{root-dir}}/tests/nix-nixos-fleet-hub/run-fleet-hub-test.sh volume

# The address the fleet hub's own nginx connects from (client addresses, Secure
# cookie, other local users kept off it) in NixOS VMs against the local `ah`.
test-nixos-fleet-hub-proxy-address:
    {{root-dir}}/tests/nix-nixos-fleet-hub/run-fleet-hub-test.sh proxy-address

# The OSS Hub appliance configuration booted in a NixOS VM on a launcher's
# cloud-init document and a blank data volume, against the local `ah` (M6).
test-nixos-oss-hub-appliance:
    {{root-dir}}/tests/nix-nixos-fleet-hub/run-fleet-hub-test.sh appliance

# The hub's PostgreSQL pair (FHA-M6): Patroni with etcd, synchronous
# replication and the router; the primary is powered off (t_hub_pg_failover).
test-nixos-hub-pg-failover:
    {{nix}} build -L ".#checks.$({{nix}} eval --impure --expr builtins.currentSystem --raw).ah-hub-pg-failover-test"

# The hub database's backups (FHA-M6): LUKS volumes, an encrypted SFTP
# repository, the restore drill, and a point-in-time restore behind the
# restore barrier, raised and obeyed by the locally built `ah` (build it
# first; t_hub_pg_backup_restore, Durable-HA M20).
test-nixos-hub-pg-backup-restore:
    {{root-dir}}/tests/nix-nixos-hub-pg-backup-restore/run-hub-pg-backup-restore-test.sh

# The hub database modules without a VM: their evaluation and refusals, and
# the alert rules' promtool unit tests (FHA-M6).
test-hub-database-modules-nix:
    system=$({{nix}} eval --impure --expr builtins.currentSystem --raw) && {{nix}} build -L ".#checks.${system}.ah-hub-database-eval-test" ".#checks.${system}.ah-hub-database-alerts-test"

# The always-on listener's read-back (finding 138) on GNOME and Plasma 6
# (Wayland) in NixOS VMs, against the packaged ah-background and its
# read-back candidate build. Not built by any workflow.
test-nixos-voice-read-back-desktop:
    {{nix}} build -L ".#checks.$({{nix}} eval --impure --expr builtins.currentSystem --raw).ah-voice-read-back-desktop-test"

# Exercise the exact SC28 devcontainer entrypoint in a NixOS VM, including
# AgentHarborFS socket permissions, readiness failures, and process cleanup.
test-devcontainer-agentharborfs-entrypoint:
    system=$({{nix}} eval --impure --expr 'builtins.currentSystem' --raw)
    {{nix}} build -L ".#checks.${system}.ah-devcontainer-agentharborfs-entrypoint-test"

# The shared devcontainer entrypoint's policy, Docker-free, with a fake daemon.
test-devcontainer-entrypoint-shell:
    bash {{root-dir}}/packaging/devcontainers/tests/ah-container-entrypoint-test.sh

# The devcontainer entrypoint with the real daemon in the smallest Family A
# image (Linux, Docker): builds the image and the debug ah, daemon and shim.
test-devcontainer-entrypoint-docker:
    #!/usr/bin/env bash
    set -euo pipefail
    image="$({{nix}} build --no-link --print-out-paths .#ah-devcontainer-entrypoint-test-image)"
    cargo build -p ah-cli --bin ah -p agentharborfs-daemon -p agentharborfs-interpose-shim
    target="${CARGO_TARGET_DIR:-{{root-dir}}/target}/debug"
    bash {{root-dir}}/packaging/devcontainers/tests/ah-container-entrypoint-docker-test.sh \
      --image-tar "$image" --bin-dir "$target"

# The hub's container form (M7) against a real Docker daemon: a stock Debian
# container as uid 65532 with one volume, the health check, the token by
# `docker exec`, `ah login` over the published HTTPS port, a restart of a
# claimed hub, and the refusal of all interfaces without TLS. The tests are
# `#[ignore]`d in the ordinary suite because they need Docker; this recipe runs
# only them (`--run-ignored only`) and FAILS, never passes, when the daemon or
# the `debian:bookworm` image is missing.
test-server-container-form-docker:
    @docker version --format '{{ "{{.Server.Version}}" }}' >/dev/null 2>&1 || { echo "test-server-container-form-docker: no reachable Docker daemon; this test cannot be skipped" >&2; exit 1; }
    @docker image inspect debian:bookworm >/dev/null 2>&1 || { echo "test-server-container-form-docker: debian:bookworm is not present locally (docker pull debian:bookworm)" >&2; exit 1; }
    "{{root-dir}}/scripts/run-test-suite.sh" cargo nextest run --locked -p ah-cli --test server_container_form --run-ignored only

# Run the nix-darwin N -> N+1 switch-flow integration test on a prepared
# macOS guest over SSH, or on an explicitly approved dedicated local Darwin host.
test-nix-darwin-switch:
    {{root-dir}}/tests/nix-darwin-switch/run-switch-test.sh

# Build/evaluate the user's local dotfiles tier-2 Agent Harbor path without
# running system-switch, home-switch, or any live activation.
test-local-dotfiles-agent-harbor-build:
    {{root-dir}}/tests/local-dotfiles-agent-harbor-build.sh

# ============================================================================
# Local Nix Profile Installation
# ============================================================================
# Build and install Agent Harbor from the local source tree into the current
# user's Nix profile, then set up the privileged snapshot daemon as a systemd
# system service (requires sudo for the service unit installation).
#
# This is useful for developers on non-NixOS Linux who want to test a local
# build without going through the full release/installer flow.
#
# On NixOS, use the declarative NixOS module instead:
#   services.agent-harbor.enable = true;
#
# What it does:
#   1. `nix profile install .#agent-harbor` — builds from local source and
#      links binaries (ah, ah-fs-snapshots-daemon, agentharborfs-fuse) into the
#      user's Nix profile (~/.nix-profile/bin/).
#   2. Installs a systemd system unit at /etc/systemd/system/ (via sudo)
#      pointing ExecStart at the Nix-profile binary. The snapshot daemon
#      requires root for CAP_SYS_ADMIN (mount operations), so it must be a
#      system service, not a user service.
#   3. Runs `sudo systemctl daemon-reload` so systemd picks up the new unit.
#
# After running this, enable and start the daemon with:
#   sudo systemctl enable --now ah-fs-snapshots-daemon

[doc('Build and install Agent Harbor into the local Nix profile')]
install-to-local-nix-profile:
    ./scripts/install-to-local-nix-profile.sh


[doc('Run a command to clean the repository of untracked files')]
clean:
  git clean -fdx \
    -e .jj \
    -e .env \
    -e .direnv \
    -e .vscode \
    -e .pre-commit-config.yaml \
    -- {{root-dir}}

# Generate shell completions for the `ah` CLI.
# Usage: just generate-completions bash > ah.bash
generate-completions shell:
    cargo run --package ah-cli --bin ah -- completions --shell {{ shell }}

# Install the git hooks: Agent Harbor's facet `<hooks>/<event>.d/50-agent-harbor`
# beside the shared facet-dispatcher, for every event in the configuration's
# `default_install_hook_types`; a commit or push made outside the dev shell
# enters it first (scripts/install-git-hooks.sh, specs/Repository-Git-Hooks.md).
# Entering the dev shell only reports. No core.hooksPath setting is changed: one
# set outside the repository is reported, with its remedy.
reinstall-pre-commit-hooks:
    ./scripts/install-git-hooks.sh {{PRECOMMIT_CONFIG}} --install-hooks

# Configure the custom merge driver for spell-check dictionaries (.cspell.json, .dic files)
# This enables automatic merging of dictionary files by unioning words from both branches
setup-git-spell:
    ./scripts/setup-git-spell-driver.py

# Auto-detect macOS code signing identity and populate user config.
# Creates ~/.config/agent-harbor-dev/env with CODESIGN_IDENTITY.
# See env.sample for all configurable variables and
# docs/contributors/how-to-set-up-code-signing-for-fskit-development.md for the full guide.
user-setup:
    ./scripts/user-setup.sh

# Telegram dev-bot management (Telegram-Chat initiative)
# ------------------------------------------------------
# All targets are prefixed `telegram-bot-` so future channel-specific
# bot managers (Slack, email, …) have their own namespaces.
#
# Two-tier per-developer state:
#   - ~/.config/agent-harbor/token-key.bin                  master encryption key
#   - ~/.config/agent-harbor-dev/telegram-bot-profiles/     one .env per bot, named by nickname
#
# The worktree's gitignored .env carries AH_TELEGRAM_BOT_NICKNAME selecting the
# active profile; .envrc loads that profile so AH_TELEGRAM_BOT_TOKEN /
# AH_TELEGRAM_BOT_CHAT_ID / AH_TELEGRAM_BOT_AGENT / AH_TELEGRAM_BOT_WORKSPACE
# are exported in this shell.
#
# See milestones/Telegram-Chat.milestones.org for the wider initiative.

# Generate the 32-byte master encryption key (M1 TokenCipher).  Idempotent.
[doc('Generate ~/.config/agent-harbor/token-key.bin (idempotent; --force to overwrite)')]
telegram-bot-key-init *args:
    ./scripts/telegram-bot-key-init.sh {{args}}

# Add a new Telegram dev-bot profile.  Prompts for token / chat_id when stdin is a TTY.
# Override non-interactively with AH_TELEGRAM_BOT_TOKEN, AH_TELEGRAM_BOT_CHAT_ID,
# AH_TELEGRAM_BOT_AGENT, AH_TELEGRAM_BOT_WORKSPACE, AH_TELEGRAM_BOT_MODEL.
[doc('Create a new Telegram-bot profile: just telegram-bot-add <nickname>')]
telegram-bot-add nickname:
    ./scripts/telegram-bot-add.sh {{nickname}}

# List every Telegram dev-bot profile, marking the currently-active one.
[doc('List Telegram-bot profiles, marking the active one')]
telegram-bot-list:
    ./scripts/telegram-bot-list.sh

# Show one profile's contents with the token masked.  Defaults to the active profile.
[doc('Show a Telegram-bot profile (token masked): just telegram-bot-show [<nickname>]')]
telegram-bot-show nickname='':
    ./scripts/telegram-bot-show.sh {{nickname}}

# Switch the active Telegram bot for this worktree (writes AH_TELEGRAM_BOT_NICKNAME
# into the worktree's .env).
[doc('Switch the active Telegram bot for this worktree: just telegram-bot-use <nickname>')]
telegram-bot-use nickname:
    ./scripts/telegram-bot-use.sh {{nickname}}

# Set the profile-wide default Telegram bot (writes AH_TELEGRAM_BOT_NICKNAME into
# the shared ~/.config/agent-harbor-dev/env so every worktree without its own
# `telegram-bot-use` selection inherits it).
[doc('Set the profile-wide default Telegram bot: just profile-wide-telegram-bot-use <nickname>')]
profile-wide-telegram-bot-use nickname:
    ./scripts/profile-wide-telegram-bot-use.sh {{nickname}}

# Print the currently-active Telegram bot (reads AH_TELEGRAM_BOT_NICKNAME from the env).
[doc('Show the currently-active Telegram bot')]
telegram-bot-current:
    ./scripts/telegram-bot-current.sh

# Register the active Telegram bot with the local daemon via REST.
[doc('Register the active Telegram bot with the local daemon (ah manager join telegram)')]
telegram-bot-register:
    ./scripts/telegram-bot-register.sh

# Remove a Telegram dev-bot profile.  Does NOT unregister from the daemon.
[doc('Remove a Telegram-bot profile (does not unregister from the daemon)')]
telegram-bot-remove nickname:
    ./scripts/telegram-bot-remove.sh {{nickname}}

# Fetch per-bot observability stats from the local daemon.
[doc('Show per-bot stats from /api/v1/manager/bots/stats')]
telegram-bot-stats:
    ./scripts/telegram-bot-stats.sh

# `--workspace` type-checks the platform crates only as far as this workspace's
# path dependencies reach into them (ah-rest-server pulls ah-auth +
# ah-platform-api; the hosted-cell checks pull ah-billing + ah-vault-sync). It
# never checks their test targets, nor platform members nothing here depends on
# (e.g. ah-platform-analytics, ah-platform-access-point). The second leg closes
# that hole.

# `Cargo.lock` must satisfy `--locked` or nothing in the workspace builds
# `--locked` at all. The recurring `detours-rs` -> `cc` edge is absent from the
# immutable pinned manifest: it began as a hand edit and was propagated through
# later merges and hand edits, not by target-specific Cargo resolution. Cargo's
# own error names neither the package nor the edge, which is why the defect was
# repeatedly misdiagnosed. The script checks the complete graph and then every
# production target filter, re-resolving and printing exact drift on failure.
#
# Builds nothing. Runs as a `check` prerequisite and in both the Nix and Windows
# prek configurations (`cargo-lock-is-locked`), so CI refuses the merge either
# way.

# Assert every workspace lockfile satisfies `cargo metadata --locked`
check-cargo-lock:
    python3 "{{root-dir}}/scripts/hooks/check-cargo-lock.py"

# Verify an altered package archive cannot bypass the committed Yarn checksums.
test-yarn-integrity:
    python3 "{{root-dir}}/scripts/test_yarn_integrity.py"

# The repair side of the gate above, and the reason the two locks cannot drift.
# `platform/` resolves against its OWN lock but depends on root crates by
# relative path, so the root `[workspace.package] version` is pinned inside
# `platform/Cargo.lock`. A root version bump invalidates BOTH locks while
# `cargo update -w` at the root refreshes only one — which is what left 0.4.0
# pins in the platform lock at the 0.5.0 bump (e214be408) and held
# `cargo-lock-is-locked` red until they were fixed by hand.
#
# Refreshes both with `cargo metadata --offline` (deliberately NOT `--locked`,
# NOT `generate-lockfile`, NOT `update`): the resolver keeps every pin it can,
# and `--offline` makes a third-party bump impossible rather than merely
# unlikely. Builds nothing, downloads nothing, and is a no-op when the locks
# already agree. FAILS — never skips — when `platform/` is not checked out.
#
# `scripts/bump-version.sh` (hence `just bump-patch|bump-minor|bump-major|
# set-version`) runs this automatically; call it by hand after any other edit
# that moves a version or a cross-workspace path dependency.

# Regenerate every workspace lockfile together (root + commercial platform)
refresh-cargo-locks *args:
    python3 "{{root-dir}}/scripts/refresh-cargo-locks.py" {{args}}

# Check Rust code for compilation errors (both workspaces)
check: check-workspace-dep-alignment check-build-script-rerun check-cargo-lock check-snapshot-daemon-units check-darwin-user-activation
    #!/usr/bin/env bash
    set -uo pipefail
    status=0
    cargo check --workspace || status=$?
    if [ -f "{{commercial-manifest}}" ]; then
      cargo check --manifest-path "{{commercial-manifest}}" --workspace --all-targets || status=$?
    fi
    exit $status

# Two separate Cargo workspaces share code by cross-workspace `path` dependency
# in both directions, but resolve their dependencies against separate lockfiles.
# Nothing in Cargo notices when a shared crate ends up compiled against
# different versions on each side — both workspaces build and test happily — so
# this asserts it explicitly. Lockfile-only; reads no network and builds nothing.
#
# It compares against whatever platform commit the gitlink pins, so it belongs
# with the pin: a submodule bump that lands a platform lockfile disagreeing with
# ours fails `check` immediately rather than months later as an inexplicable
# runtime difference between what platform CI tested and what we ship.

# Assert boundary-crossing deps resolve identically in both Cargo workspaces
check-workspace-dep-alignment:
    python3 "{{root-dir}}/scripts/check-workspace-dep-alignment.py"

# A build script that prints no `rerun-if-changed`/`rerun-if-env-changed` is
# rerun on every change to any file in its package, which rebuilds the package
# (editing one test under `tests/` recompiled all of ah-cli).
# Presence-only: see the script's docstring. Runs `cargo metadata --no-deps` only.

# Check that every workspace build script declares its inputs to Cargo
check-build-script-rerun:
    python3 "{{root-dir}}/scripts/check_build_script_rerun.py"

# The dependency graph against the pinned RustSec advisory database and
# deny.toml (specs/Dependency-Advisories.md), offline: the config check's
# tests, the config check with its review-by dates and the snapshot's age
# (each warns before it fails), then cargo-deny. Logs the snapshot's commit.
# Run at the promotion of `agents` to `dev`.
check-cargo-deny:
    "{{root-dir}}/scripts/check-cargo-deny.sh"

# Move the pinned advisory database to a commit (default: the tip of its main
# branch), in flake.nix and flake.lock only, and print the commit message the
# bump lands with, on its own (specs/Dependency-Advisories.md, DAD-AREQ6).
bump-advisory-db rev="":
    "{{root-dir}}/scripts/bump-advisory-db.sh" {{rev}}

# Judge a `repro build --measure=trace --write-report=<file>` report for the
# cache-substitution CI check: pass iff no build action executed, else name
# each executed action with the portable cache's reason and say whether the run
# published (milestones/Reprobuild-Dev-Environment.milestones.org, M8).
# `publisher` is configured|absent|unknown; `summary` and `outputs` are files to
# append a Markdown verdict and key=value lines to (CI passes
# $GITHUB_STEP_SUMMARY and $GITHUB_OUTPUT); empty means none.
check-cache-substitution report publisher="unknown" summary="" outputs="":
    python3 "{{root-dir}}/scripts/check_cache_substitution.py" "{{report}}" --publisher="{{publisher}}" --summary="{{summary}}" --outputs="{{outputs}}"

# The fleet backfill reconciliation's tests (Fleet-Session-Archive.md §3, "The backfill's reconciliation").
test-session-import-reconcile:
    cd "{{root-dir}}" && python3 -m unittest scripts/test_session_import_reconcile.py

# The session search's acceptance comparison's tests (Fleet-Session-Archive.md §4, "The acceptance comparison").
test-session-search-baseline-compare:
    cd "{{root-dir}}" && python3 -m unittest scripts/test_session_search_baseline_compare.py

# The cache-substitution verdict's tests, three real build reports included.
test-check-cache-substitution:
    cd "{{root-dir}}" && python3 -m unittest scripts/test_check_cache_substitution.py

# The Manager fork measurement script's tests: what its production-stage
# mechanism (`proxy-fed-baseline-prod`) hands the proxy and reads back
# (specs/Manager-Agent.md FM-AREQ36).
test-measure-manager-fork-live:
    cd "{{root-dir}}" && python3 -m unittest -q scripts.test_measure_manager_fork_live

# The app-icon master's tests: rendering, the WCAG contrast measurement and
# the Dock-size legibility of the icon (specs/Brand-Style-Guide.md).
test-app-icon:
    cd "{{root-dir}}" && python3 -m unittest scripts/app_icon/test_app_icon.py

# Render an app-icon contact sheet (every colouring x Dock sizes x light and
# dark Dock) for a visual design review; pass `--neighbour PNG` to place real
# app icons beside it. See milestones/App-Icon-Dock-Legibility.milestones.org.
app-icon-contact-sheet candidates out *args:
    cd "{{root-dir}}" && python3 -m scripts.app_icon.contact_sheet "{{candidates}}" "{{out}}" {{args}}

# Where the dev environment's core tools resolve from: under an activated
# Reprobuild env, every one should be a store path, not a host install.
dev-env-tools:
    for tool in rustc cargo node python3 just; do printf '%-8s %s\n' "$tool" "$(command -v "$tool" || echo MISSING)"; done

# The Linux snapshot-daemon units: every systemd package format installs the
# canonical ones and the program they start, none gives the daemon a private
# mount namespace, and the socket is the machine-wide path clients resolve.
# See the script header.
check-snapshot-daemon-units:
    "{{root-dir}}/scripts/check-snapshot-daemon-units.sh"

# The unit check's own test: it passes on this tree, and fails, naming the
# break, on each broken copy of its inputs.
test-check-snapshot-daemon-units:
    @"{{root-dir}}/tests/check-snapshot-daemon-units-test"

# The macOS per-user daemon handoff is a LaunchAgent, not a root activation
# call: evaluates the nix-darwin modules with the locked nix-darwin
# (specs/Packaging.md "Activation Procedure").
check-darwin-user-activation:
    "{{root-dir}}/scripts/check-darwin-user-activation.sh"

# SBI-M1 invariant: the static command-trace shim must be a zero-DT_NEEDED,
# zero-undefined-dynsym cdylib (else it cannot inject into a libc-less target).
# See specs/Static-Binary-Command-Interception.md. x86_64-linux only.
check-static-shim:
    ./scripts/check-static-shim-invariants.sh

# The one-click cloud launcher templates under packaging/cloud-launchers/, run
# through the real offline validators (tofu validate on every Terraform module
# and the OCI stack, cfn-lint, bicep build == azuredeploy.json, packer
# validate) and then the crate's test, which feeds every rendered first-boot
# document to `cloud-init schema`. Nothing touches a cloud; `tofu init` and
# `packer init` download provider plugins from the public registries.
validate-cloud-launchers:
    "{{root-dir}}/packaging/cloud-launchers/validate-offline.sh"
    AH_REQUIRE_CLOUD_VALIDATORS=1 just test-rust-package-focused ah-cloud-bootstrap

# Build the mock-agent ACP example client.
#
# Separate from `build-rust-test-binaries` on purpose: `--example` is a GLOBAL
# cargo target filter, so folding it into CARGO_BUILD_RUST_TEST_BINARIES would
# make that one invocation build ONLY examples and skip every lib/bin/cdylib in
# the set (see the warning above those variables). It therefore needs its own
# cargo call.
build-mock-agent-acp-example:
    {{CARGO_DEBUG_ENV}} {{rqj}} cargo build {{CARGO_BUILD_JOBS}} -p mock-agent --example acp_client

# Build all test binaries needed for Rust workspace tests
build-rust-test-binaries: build-fuse-test-binaries build-mock-agent-acp-example
    {{CARGO_DEBUG_ENV}} {{rqj}} cargo build {{CARGO_BUILD_JOBS}} {{CARGO_BUILD_RUST_TEST_BINARIES_PLATFORM}}

# Clean up the CI skipped tests directory before running tests
# This ensures we start with a fresh slate for tracking skipped tests
clean-ci-skipped-tests:
    rm -rf "{{root-dir}}/.ci-skipped-tests"

# Collect and display skipped tests report (markdown format)
report-skipped-tests:
    @"{{root-dir}}/scripts/collect-skipped-tests.sh" --format=markdown

# Collect skipped tests report in text format
report-skipped-tests-text:
    @"{{root-dir}}/scripts/collect-skipped-tests.sh" --format=text

# Collect skipped tests report for GitHub Actions (writes to GITHUB_OUTPUT)
report-skipped-tests-github:
    @"{{root-dir}}/scripts/collect-skipped-tests.sh" --github-output

# ---------------------------------------------------------------------------
# JUnit XML test-result inspection
# ---------------------------------------------------------------------------
# These targets wrap scripts/parse-test-results.py which reads the JUnit XML
# that cargo-nextest emits (configured in .config/nextest.toml).
# Run any test target first to generate the XML, then inspect results here.

# Show test-result summary (pass/fail/skip/error counts)
[positional-arguments]
test-results *args:
    python3 "{{root-dir}}/scripts/parse-test-results.py" "$@" summary

# List failed and errored tests
[positional-arguments]
test-results-failed *args:
    python3 "{{root-dir}}/scripts/parse-test-results.py" "$@" failed

# List passed tests with execution time
[positional-arguments]
test-results-passed *args:
    python3 "{{root-dir}}/scripts/parse-test-results.py" "$@" passed

# List skipped tests
[positional-arguments]
test-results-skipped *args:
    python3 "{{root-dir}}/scripts/parse-test-results.py" "$@" skipped

# Print captured output for all failed tests
[positional-arguments]
test-results-failures *args:
    python3 "{{root-dir}}/scripts/parse-test-results.py" "$@" failure-output

# Print captured output for a specific test (substring match)
[positional-arguments]
test-results-output name *args:
    python3 "{{root-dir}}/scripts/parse-test-results.py" "${@:2}" test-output "{{name}}"

# Rerun only the tests that failed in the last nextest run.
# Reads the JUnit XML (auto-detected) to build a nextest filter expression,
# then runs those tests with the single profile.
# Pass extra nextest args after the target name (e.g. --no-capture).
# A line recipe, so it runs in the dev shell (see `test-rust-package`).
[positional-arguments]
test-rust-rerun-failed *args: build-rust-test-binaries
    filter=$(python3 "{{root-dir}}/scripts/parse-test-results.py" rerun-filter); \
    echo "Rerunning failed tests with filter:"; \
    echo "  $filter"; \
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" "{{root-dir}}/scripts/xvfb-run-test.sh" \
        bash -c "CI_SKIP_TRACKER_WORKSPACE_ROOT={{root-dir}} {{CARGO_DEBUG_ENV}} cargo nextest run {{CARGO_BUILD_JOBS}} --profile single -E '$filter'$({{quote-args}})"

# Two legs: this workspace, then the commercial platform workspace when the
# `platform/` submodule is checked out. BOTH legs always run — the platform leg
# is not skipped just because the first leg failed — and the recipe exits
# non-zero if either failed, so a red platform suite cannot hide behind a green
# parent one. Set AH_SKIP_PLATFORM_TESTS=1 to run only this workspace.
#
# The platform leg runs only for an UNQUALIFIED `just test-rust`. Two reasons,
# both about not doing something surprising with the arguments:
#   1. Meaning. Selectors written for this workspace do not transfer — an
#      `-E 'package(ah-cli)'` matches nothing over there, and nextest exits 4
#      on an empty selection, so forwarding would fail a run the user had
#      deliberately narrowed.
#   2. Surprise. A narrowed run is a request about THIS workspace; widening it
#      to a second workspace the caller did not name would run tests they did
#      not ask for.
# Narrowed runs therefore say so rather than half-doing it; `just test-platform
# <args>` remains available for narrowing the platform side.
#
# A line recipe (one shell command joined with `\`), so it runs in the dev
# shell: a shebang recipe bypasses `set shell` (see `test-rust-package`).

# Run Rust tests (this workspace + the commercial platform workspace)
[positional-arguments]
test-rust *args: clean-ci-skipped-tests build-loop-driver build-rust-test-binaries
    status=0; \
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" "{{root-dir}}/scripts/xvfb-run-test.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" AH_TEST_OUTER_CARGO_SELECTION="{{RUST_TEST_SELECTOR_PLATFORM}} {{RUST_TEST_EXCLUDES_PLATFORM}}" {{CARGO_DEBUG_ENV}} cargo nextest run {{NEXTEST_BUILD_JOBS}} {{RUST_TEST_SELECTOR_PLATFORM}} {{RUST_TEST_EXCLUDES_PLATFORM}}'"$({{quote-args}})"'; status=$?; "{{root-dir}}/scripts/collect-skipped-tests.sh" --format=text 2>/dev/null || true; exit $status' || status=$?; \
    if [ "$#" -eq 0 ]; then \
      just test-platform || status=$?; \
    else \
      echo "note: extra args given, so the commercial platform leg was skipped."; \
      echo "      run 'just test-platform' (or 'just test-platform <args>') for it."; \
    fi; \
    exit $status

# Single-test runs fall through to the commercial platform workspace when the
# name matches nothing here. nextest exits 4 ("no tests to run") for an
# unmatched filter, which is what triggers the second leg — so
# `just test-rust-single m0b_schema_security` finds a platform-only test
# instead of reporting no match and stopping, without paying for a platform
# build on the common case where the test lives in this workspace.

# Run one test by name (falls through to the commercial platform workspace)
# `build-loop-driver` because `ah review changes|codebase` (and `ah exec`'s
# other workflows) run the compiled ah-lib loops: a test that drives the real
# `ah review` against a checkout without `ah-lib/dist` would fail on a missing
# artifact rather than on its own subject.
#
# A package selection in the arguments (`-p <crate>`, `--package <crate>`)
# replaces the workspace-wide selector instead of being added to it: cargo
# resolves `--workspace -p <crate>` to EVERY member, silently ignoring the `-p`,
# so the run would build the whole workspace. Such a run also does not fall
# through to the platform workspace, because the named package already says
# where the test lives. `test-rust-package-focused` remains the narrow recipe:
# this one still pre-builds the helper binaries.
#
# Nextest's exit 4 ("no tests to run") falls through to the platform workspace
# only when there is actually a second workspace to search. Without the `-f`
# guard an absent submodule would turn it into the no-op success of
# `test-platform-impl`, so a typo'd test name would report GREEN having run
# nothing at all.
#
# A LINE recipe (one shell command joined with `\`), not a `#!/usr/bin/env
# bash` one: a shebang recipe bypasses `set shell` (`scripts/nix-env.sh`), so
# outside the dev shell it ran with the caller's PATH, without the dev shell's
# cargo-nextest and PostgreSQL (see `test-rust-package`).
[doc('Run tests by name across the whole workspace (slow; prefer test-rust-package-focused <crate> <filter>)')]
[positional-arguments]
test-rust-single *args: clean-ci-skipped-tests build-loop-driver build-rust-test-binaries
    status=0; \
    selector='{{RUST_TEST_SELECTOR_PLATFORM}} {{RUST_TEST_EXCLUDES_PLATFORM}}'; \
    package_selected=0; \
    for a in "$@"; do \
      case "$a" in \
        -p|-p?*|--package|--package=*) package_selected=1 ;; \
      esac; \
    done; \
    if [ "$package_selected" -eq 1 ]; then \
      selector=''; \
    fi; \
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" "{{root-dir}}/scripts/xvfb-run-test.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" AH_TEST_OUTER_CARGO_SELECTION="'"$selector"'" {{CARGO_DEBUG_ENV}} cargo nextest run {{NEXTEST_BUILD_JOBS}} '"$selector"' --profile single'"$({{quote-args}})"'; status=$?; "{{root-dir}}/scripts/collect-skipped-tests.sh" --format=text 2>/dev/null || true; exit $status' || status=$?; \
    if [ "$status" -eq 4 ] && [ "$package_selected" -eq 0 ] && [ -f "{{commercial-manifest}}" ]; then \
      echo "No match in this workspace — retrying in the commercial platform workspace..."; \
      status=0; \
      just test-platform-single "$@" || status=$?; \
    fi; \
    exit $status

# Run tests for a single package (avoids `--workspace` enumeration overhead).
# Routes to the commercial platform workspace when `pkg` is one of ITS members
# (ah-platform-api, ah-auth, ah-billing, ...) rather than one of ours. The
# membership probe is `cargo metadata --no-deps`, which reads manifests only and
# does not build anything.

# Run tests for a single package in either workspace. `build-loop-driver` for the
# same reason as `test-rust-single`: `ah review` runs the compiled ah-lib loop.
#
# `*args` reach nextest one-for-one with their quoting intact, so a multi-term
# filter works: `just test-rust-package ah-rest-server -E 'test(a) | test(b)'`
# (see `quote-args` at the top of this file).
#
# A LINE recipe, not a `#!/usr/bin/env bash` one: a shebang recipe bypasses
# `set shell` (`scripts/nix-env.sh`), so run from a terminal outside the dev
# shell it found the user's own cargo but not the dev shell's PostgreSQL, and
# `with-ephemeral-postgres.sh` refused with "'initdb' not found on PATH" while
# `test-rust-package-focused` (a line recipe) passed. `"$1"` is `pkg`; the
# caller's `*args` are `"${@:2}"`.
[doc("Run one package's tests in either workspace (pre-builds the helper binaries)")]
[positional-arguments]
test-rust-package pkg *args: clean-ci-skipped-tests build-loop-driver build-rust-test-binaries
    if [ -f "{{commercial-manifest}}" ] && \
       cargo metadata --no-deps --format-version 1 --manifest-path "{{commercial-manifest}}" 2>/dev/null \
         | python3 -c 'import json,sys; sys.exit(0 if "{{pkg}}" in [p["name"] for p in json.load(sys.stdin)["packages"]] else 1)'; then \
      echo "{{pkg}} is a commercial platform crate — running it there."; \
      exec just test-platform-package "{{pkg}}" "${@:2}"; \
    fi; \
    exec "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c "CI_SKIP_TRACKER_WORKSPACE_ROOT=\"{{root-dir}}\" {{CARGO_DEBUG_ENV}} cargo nextest run -p {{pkg}} --profile single$(shift; {{quote-args}})"

# NSP10: `packer validate` on the AWS session base image template, offline,
# and the tags it applies (tests/packer-session-image/). Builds Packer and its
# Amazon plugin from pinned sources through Nix on first use.
test-packer-session-image:
    ./tests/packer-session-image/run.sh

# AWP4: the reference AWS account module's local checks
# (contrib/terraform/aws-session-provisioning/tests/run.sh): the reaper's
# decisions and its code against Moto's EC2, the rendered IAM policies through
# a local policy evaluator, validate and plans with a secret scan, and the
# credential minting script. Runs in a network namespace with only loopback,
# so nothing reaches AWS. Pass check names (unit reaper policies plans mint)
# to run a subset. Builds Terraform and its providers through Nix on first use.
[positional-arguments]
test-aws-session-provisioning-module *checks:
    ./contrib/terraform/aws-session-provisioning/tests/run.sh "$@"

# The AWS session image's agent CLI step (infra/packer/scripts/install-agents.sh)
# run for real against local release archives: the pinned agent installs only
# after its SHA-256 and version match (specs/Cloud-VM-Base-Images.md §3.0,
# "Agent CLIs"). No network, no root.
test-packer-install-agents:
    python3 -I ./tests/packer-session-image/test_install_agents.py

# NSP10: the AWS session base image's provisioning scripts on a real local
# VM (Ubuntu 24.04 cloud image under QEMU/KVM), whose guest enrolls with a
# local `ah server start` and runs a session (tests/nsp10-session-guest/).
# Needs /dev/kvm; downloads the cloud image (~600 MB) into NSP10_VM_DIR or a
# fresh temporary directory.
test-nsp10-session-guest:
    cargo build -p ah-cli --bin ah
    AH_BIN="${CARGO_TARGET_DIR:-target}/debug/ah" ./tests/nsp10-session-guest/run.sh

# NSP7: a prepared starting point delivered as a bundle to a plain local VM
# (Ubuntu 24.04 cloud image under QEMU/KVM, nothing of Agent Harbor in it):
# the Reprobuild backend's delivery bundles, built with the dev shell's
# packaged `repro` (crates/ah-reprobuild-cache/tests/nsp7_bundle_delivery.rs).
# Needs /dev/kvm, Nix and the cloud image (~600 MB, cached under the
# target directory's tmp/nsp7, or AH_NSP7_BASE_IMAGE). The tests run in a
# transient user service, not under this shell: a build under a preload shim
# (Agent Harbor's command trace shim re-adds itself to every child) records
# the shim as an input, and no record made there matches anywhere else.
# Pass a test name to run one; the tests run one at a time (one VM each).
[positional-arguments]
test-nsp7-bundle-delivery *args:
    #!/usr/bin/env bash
    set -euo pipefail
    env_file="$(mktemp)"
    trap 'rm -f "$env_file"' EXIT
    export -p | grep -v -e ' LD_PRELOAD=' >"$env_file"
    systemd-run --user --pipe --wait --quiet --collect --working-directory="{{root-dir}}" \
      bash -c '. "$0"; unset LD_PRELOAD; export AH_NSP7_VM_GATE=1; exec just test-rust-package-focused ah-reprobuild-cache -j 1 --test nsp7_bundle_delivery "${@:1}"' \
      "$env_file" "$@"

# NSP10: the AWS launcher's fallback for an account without the session base
# image (crates/ah-reprobuild-cache/tests/nsp10_plain_ami_bundle_fallback.rs):
# against a recording EC2 endpoint, the launcher requests Canonical's plain
# Ubuntu 24.04 image and delivers the starting point as a bundle over pinned
# SSH to a local QEMU/KVM VM booted from the launch's user data, which then
# builds without recompiling; with a tagged image it takes the image path.
# Needs what test-nsp7-bundle-delivery needs, and runs the same way (a
# transient user service, the VM gate on).
[positional-arguments]
test-nsp10-plain-ami-bundle-fallback *args:
    #!/usr/bin/env bash
    set -euo pipefail
    env_file="$(mktemp)"
    trap 'rm -f "$env_file"' EXIT
    export -p | grep -v -e ' LD_PRELOAD=' >"$env_file"
    systemd-run --user --pipe --wait --quiet --collect --working-directory="{{root-dir}}" \
      bash -c '. "$0"; unset LD_PRELOAD; export AH_NSP7_VM_GATE=1; exec just test-rust-package-focused ah-reprobuild-cache -j 1 --test nsp10_plain_ami_bundle_fallback "${@:1}"' \
      "$env_file" "$@"

# NSP10 (CVA-AREQ3): an AWS session whose account and region hold no session
# image runs on the plain base image, through both REST routes
# (crates/ah-cli/tests/nsp10_plain_ami_fallback.rs). Against a recording EC2
# endpoint, a locally started `ah server start` launches Canonical's Ubuntu
# 24.04 image; a local QEMU/KVM VM booted from that launch's user data stands
# in for the instance, is provisioned over pinned SSH, enrolls and runs the
# session's agent; the negative controls run first. Needs /dev/kvm, QEMU,
# cloud-localds and the cloud image (~600 MB, cached under the target
# directory's tmp/nsp7, or AH_NSP7_BASE_IMAGE). Runs in a transient user
# service like test-nsp7-bundle-delivery; pass a test name to run one.
[positional-arguments]
test-nsp10-plain-ami-fallback *args:
    #!/usr/bin/env bash
    set -euo pipefail
    env_file="$(mktemp)"
    trap 'rm -f "$env_file"' EXIT
    export -p | grep -v -e ' LD_PRELOAD=' >"$env_file"
    systemd-run --user --pipe --wait --quiet --collect --working-directory="{{root-dir}}" \
      bash -c '. "$0"; unset LD_PRELOAD; export AH_NSP7_VM_GATE=1; exec just test-rust-package-focused ah-cli -j 1 --test nsp10_plain_ami_fallback "${@:1}"' \
      "$env_file" "$@"

# AWP2 (AWC-AREQ5 L2): the guest's own dead-man
# (crates/ah-cloud-vm/tests/aws_awp2_dead_man.rs). A contract launch of the
# plain base image against the recording EC2 endpoint; its user data, booted
# unchanged on two local QEMU/KVM VMs of the pinned plain base image, powers
# each off at its own deadline with no client present. About eight minutes.
# Needs /dev/kvm, QEMU, cloud-localds and the cloud image, as
# test-nsp10-plain-ami-fallback.
[positional-arguments]
test-awp2-dead-man *args:
    #!/usr/bin/env bash
    set -euo pipefail
    env_file="$(mktemp)"
    trap 'rm -f "$env_file"' EXIT
    export -p | grep -v -e ' LD_PRELOAD=' >"$env_file"
    systemd-run --user --pipe --wait --quiet --collect --working-directory="{{root-dir}}" \
      bash -c '. "$0"; unset LD_PRELOAD; export AH_NSP7_VM_GATE=1; exec just test-rust-package-focused ah-cloud-vm --test aws_awp2_dead_man "${@:1}"' \
      "$env_file" "$@"

# Fleet-Connect M13: the two-machine acceptance gate.
#
# Runs the whole story on real components — a real server, two real per-user
# daemons (the second container-backed), real enrollment channels and real
# agent processes, with the LLM the only stand-in. The harness refuses to start
# if a mocked executor, task manager or enrollment channel is wired into the
# acceptance path, because a mock there lets the walk pass while proving
# nothing about the composition the gate exists to test.
#
# The guard itself runs anywhere. The WALK needs two hosts and a container
# runtime, so it is a separate target rather than part of `just test-rust`:
# a gate that silently skipped when its second machine was missing would be
# worse than one that is not run at all.
[positional-arguments]
test-fleet-connect-e2e *args:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "Fleet-Connect acceptance gate — harness guard"
    just test-rust-package-focused fleet-connect-e2e "$@"
    echo "Fleet-Connect acceptance gate — two-machine walk"
    # The walk is `#[ignore]`d, so it needs `--run-ignored`: without it nextest
    # reports a green run having executed nothing, which is the one outcome a
    # gate must never produce. It fails loudly when host B is unconfigured —
    # see `RemoteHostConfig::from_env` for the variables and why it refuses to
    # skip. The arguments are deliberately NOT forwarded here: a filter meant for
    # the guard package matches nothing in this binary, and nextest's exit 4
    # for "no tests to run" would fail the recipe for the wrong reason.
    just test-rust-package-focused ah-cli \
      --test fleet_connect_acceptance_walk_m13 --run-ignored ignored-only

# DBISO-M7, exact embedding (specs/Database-Promotion-Gates.md § Rules, rule 4):
# copy the tree to a scratch directory, build ah-local-db's
# `embedded_migration_sets` example with a scratch CARGO_TARGET_DIR, then add,
# edit and delete migration files (both roots) without touching a Rust source,
# rebuild incrementally each time and check that the head version and set
# digest the binary reports follow the files on disk. The real tree and the
# shared target are never written; the scratch copy is removed afterwards.
# `--falsify` makes the build script watch only itself (the pre-fix
# behaviour) and passes only if the test then reports a stale embedding.
# Other flags: `--jobs N`, `--keep`, `--source DIR`.
[doc('Prove that adding/editing/deleting a migration file changes the embedded set on an incremental rebuild')]
[positional-arguments]
test-incremental-migration-embedding *args:
    python3 "{{root-dir}}/scripts/test-incremental-migration-embedding.py" "$@"

# Run focused tests for a single package without pre-building the global
# helper-binary set. Use this only for tests that do not spawn repo helper
# binaries from target/debug; use test-rust-package when in doubt. A test
# whose other-package binaries are declared as nextest setup scripts
# (`.config/nextest.toml`, e.g. `scripts/build-workspace-binaries-for-tests.sh`)
# gets them built fresh here too: nextest runs the setup for the selected
# tests, whichever recipe started it.
#
# A `-E` filter alone does not narrow the BUILD: nextest builds every test
# target of the package first (for ah-cli about 470 binaries, 54 GiB) and
# filters only when it runs them. When the filter names its binaries exactly
# (`binary_id(=<pkg>::<test>)`, `binary(=<test>)`, ...), the recipe adds the
# matching `--test`/`--lib`/`--bin` options, so only those are built
# (scripts/focused_test_targets.py says which filters it can bound, and
# prints what it did). They precede the caller's arguments, inside the
# `bash -c` string.
[doc("Run one package's tests, building only that package (the fastest single-test loop)")]
[positional-arguments]
test-rust-package-focused pkg *args: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p {{pkg}} --profile single'"$(python3 "{{root-dir}}/scripts/focused_test_targets.py" "$@")$(shift; {{quote-args}})"

[doc("Count the user-facing literals left in a namespace (--namespace <ns>) or under paths by the literal-string rule, in every file whether or not it imports the l10n runtime and ignoring eslint-disable comments (specs/Localization.md § Source-code checks); --max N fails above N, --json prints the findings")]
[positional-arguments]
l10n-literal-count *args:
    yarn tsx scripts/l10n-literal-count.ts "$@"

[doc("Check the localization catalogs (specs/Localization.md § Catalog checker): the WebUI's PO trees by rules 1-6, and that every Rust crate's l10n/en literals file is what extraction writes")]
l10n-check:
    yarn tsx scripts/l10n-check.ts
    just l10n-extract --check

[doc("Extract the WebUI's t`…`/tn literals into webui/l10n/templates/<namespace>.pot, merge every locale's .po (fuzzy carry-forward) and write the msg typings, then the t!/tn! literals of every Rust crate with an l10n/en tree into its l10n/en/<namespace>.literals.ftl (specs/Localization.md § Message API, Extraction); --check fails on a stale file instead of writing")]
[positional-arguments]
l10n-extract *args:
    yarn tsx scripts/l10n-extract-webui.ts "$@"
    cargo run -q -p ah-l10n --features build --bin ah-l10n-extract -- "$@" $(for d in crates/*/l10n/en; do dirname "$(dirname "$d")"; done)

[doc("Run the Semantic Index retrieval evaluation (SI-AREQ5) and print recall@5/@10 per query class; add --misses to list the queries not found, --ranks for every rank")]
[positional-arguments]
eval-semantic-index *args:
    cargo run -q -p ah-semantic-index --example evaluate -- --root "{{root-dir}}" "$@"

[doc("Run M9i's end-to-end link test from the OS (xdg-mime, xdg-open, ah-url-handler, ah open) under Xvfb; builds ah-url-handler beside ah first")]
[positional-arguments]
test-url-handler-e2e *args: clean-ci-skipped-tests
    cargo build -p ah-url-handler
    "{{root-dir}}/scripts/xvfb-run-test.sh" "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-cli --profile single -E "binary(=url_handler_xdg_m9i)" '"$({{quote-args}})"

# SAC-M8 (milestones/2026-12-04-Shared-Agent-Configuration.milestones.org):
# every agent of the plan's list that is installed on this host is launched
# through `ah <agent>` with one command, rule, subagent, hook and deny rule,
# given `/review src/lib.rs`, and checked against the model requests Agent
# Harbor's transparent capture recorded and the hook's file. The matrix checks
# what the agent sends, not what a model answers: every launch has dummy
# credentials only, and the capture routes it to a local stand-in provider
# (`llm-api-proxy test-server` playing a scenario the harness writes) and
# refuses every other outside connection of a process its connect shim loads
# into (a static binary such as Grok Build's is reached through its base-URL
# variables only; Muse's is never run). The operator's own agent logins,
# keyring and GitHub CLI are never read. Each launch runs with private
# HOME/TMPDIR, no XDG variables and its own session bus (dbus-run-session,
# activating nothing, so no keyring is reachable). The three matrix tests are
# `#[ignore]`d in the ordinary suite (they run every installed agent for
# minutes); `--run-ignored all` runs them and the harness's own unit tests.
#
# Agents not installed, never run (zcode) or blocked (an agent that will not
# run against the stand-in, with the observed reason) are reported by name
# (the skip report below lists them); with AH_TEST_REQUIRE_REAL_AGENTS=1 a
# missing agent fails. The capture wrapper and the stand-in are `llm-api-proxy`
# beside `ah`, built first, with the command-trace shim the wrapper preloads
# into a native agent to redirect its connections: without it `ah` launches a
# native agent uncaptured, straight to its real provider (gpu-server-002,
# 2026-12-15, a fresh target directory: Claude Code, Codex and MiniMax Code
# sent their dummy keys to their real providers).
[doc("Run the SAC-M8 real-agent matrix: each installed agent launched through ah with the shared configuration and dummy credentials, routed through the capture to a local stand-in provider, and checked against the requests it sent")]
[positional-arguments]
test-agent-config-e2e *args: clean-ci-skipped-tests
    {{CARGO_DEBUG_ENV}} cargo build -p llm-api-proxy --bin llm-api-proxy
    {{CARGO_DEBUG_ENV}} cargo build {{CARGO_BUILD_AH_COMMAND_TRACE_SHIM}}
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-cli --profile single --test agent_config_sac_m8 --run-ignored all --no-capture'"$({{quote-args}})"'; status=$?; "{{root-dir}}/scripts/collect-skipped-tests.sh" --format=text 2>/dev/null || true; exit $status'

# SAC-M16's AGENTS.md measurement (crates/ah-cli/tests/agent_config_sac_m16.rs):
# every installed launcher agent, on SAC-M8's matrix harness and stand-in
# provider, with dummy credentials only. `AH_SAC_M16_AGENTS=claude,codex`
# narrows the rows; `AH_SAC_MATRIX_RUN=<id>` judges recorded runs again.
[doc("Run SAC-M16's real-agent AGENTS.md measurement (every installed launcher agent, stand-in provider)")]
[positional-arguments]
test-agents-md-e2e *args: clean-ci-skipped-tests
    {{CARGO_DEBUG_ENV}} cargo build -p llm-api-proxy --bin llm-api-proxy
    {{CARGO_DEBUG_ENV}} cargo build {{CARGO_BUILD_AH_COMMAND_TRACE_SHIM}}
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-cli --profile single --test agent_config_sac_m16 --run-ignored all --no-capture'"$({{quote-args}})"'; status=$?; "{{root-dir}}/scripts/collect-skipped-tests.sh" --format=text 2>/dev/null || true; exit $status'

# SAC-M9: the real Antigravity application (macOS, /Applications/Antigravity.app)
# and the real Cursor application (found by its bundle id: /Applications/Cursor.app
# or /Applications/Grok Build.app), each on a profile of its own, over a workspace
# Agent Harbor delivered a command and rules into by rule 3. The filter selects
# both tests (sac_m9_gui_launchers_rule3_delivery and its _cursor twin). They open
# windows on this host's display, so they run only here, behind AH_SAC_M9_GUI=1;
# without it each prints SKIP-LOUD. The filter does not select
# sac_m9_antigravity_signed_in_command_runs, and the recipe never sets
# AH_SAC_M9_ANTIGRAVITY_PROFILE: that test runs on an operator's signed-in
# profile only when someone runs it by name with both variables set.
[doc("Run the SAC-M9 GUI tests (macOS; opens Antigravity and Cursor on session-private profiles)")]
[positional-arguments]
test-sac-m9-gui *args: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" bash -c 'AH_SAC_M9_GUI=1 {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-agents --profile single --test agent_config_sac_m9 sac_m9_gui_launchers_rule3_delivery --no-capture'"$({{quote-args}})"

[doc("Run the LU-M3 and LU-M6 attached-viewer tests (they need the attach-tui-seam feature)")]
[positional-arguments]
test-live-upgrades-viewer *args: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-cli --features attach-tui-seam --profile single -E "binary(live_upgrades_m3) | binary(viewer_runner_replacing_lu_m6)" '"$({{quote-args}})"

# Live-Upgrades LU-AREQ7: what lets a build run beside the previous fleet
# pin's, in both directions, through a daemon hand-over and its rollback. The
# SessionEvent SSZ golden bytes (the pinned build's bytes decode here, and this
# build writes them), the decoders of older layouts, and the migration runner
# opening a database a newer build migrated (class `ahead`). Run on every pin
# candidate before the pin is cut (specs/Live-Upgrades.md § Fleet Procedure).
[doc("Run the cross-pin compatibility checks a pin candidate must pass (LU-AREQ7)")]
[positional-arguments]
test-pin-compatibility *args: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-rest-api-contract -p ah-core -p ah-db-migrations -p ah-local-db --profile single -E "binary(session_event_wire_golden) | binary(awaiting_input_kind_lu_m5) | binary(awaiting_input_mixed_build) | binary(commit_patch_id_mixed_build) | binary(newer_build_database) | (package(ah-db-migrations) & test(/newer_build/))" '"$({{quote-args}})"

# Plugin Framework X10: the complete `ah-plugin-host` package — its unit tests
# and the integration tests the generic `--lib` shard never runs — except the
# namespace tests (foreign /proc, hidepid), which need unprivileged user
# namespaces (see `test-plugin-host-namespaces`). Required on Linux and macOS
# (ci.yml `test`).
[positional-arguments]
test-plugin-host *args: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-plugin-host --profile single -E "not test(/^process::tests::namespace::/)"'"$({{quote-args}})"

# Plugin Framework X10: `ah-plugin-host`'s namespace tests — the foreign-/proc
# test, the RR4-1 `hidepid` test (a dead tree is never provable through a
# `hidepid` /proc) and the RR5-2 hidden-escapee test (a same-uid, non-dumpable
# `setsid()` escapee that `hidepid=ptraceable` hides from the capability-less
# reaper is still killed through the subreaper's children, and the kill is
# answered "unconfirmed"). They build user + PID + mount namespaces with
# `unshare` (the `hidepid` ones remount the namespace's own /proc; a
# single-uid namespace suffices: `hidepid` hides a non-dumpable process even
# from its own uid without `CAP_SYS_PTRACE`) and FAIL (never skip) without
# unprivileged user namespaces, so they run where those are verified: ci.yml's
# `sandbox-isolation` job (Linux). `--no-tests=fail`: a renamed test cannot
# turn this into a run of nothing. Not covered here: the `LinuxCgroup`
# containment (this run is not pinned to a delegated cgroup).
[positional-arguments]
test-plugin-host-namespaces *args: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-plugin-host --profile single --lib --no-tests=fail -E "test(/^process::tests::namespace::/)"'"$({{quote-args}})"

# `ah-delegated-agent-session`'s native sandbox tests, which need a host that
# permits the sandbox its own PRIVATE MOUNT TREE. `provision` only records a
# handle; the tree is built on first `run`, and a persistent runner without
# the privilege fails there with "Failed to establish the sandbox's private
# mount tree: Failed to mount /proc: EPERM". The unit shard runs on such a
# runner, so these are excluded from `RUST_TEST_UNIT_FILTER` and listed here
# instead -- exactly as `process::tests::namespace::` is, and for the same
# reason. The `Sandbox isolation` job asks for an ephemeral guest.
[positional-arguments]
test-delegated-session-native-sandbox *args: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" "{{root-dir}}/scripts/in-delegated-cgroup.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-delegated-agent-session --profile single --lib --no-tests=fail -E "test(/^sandbox::linux_native_tests::/)"'"$({{quote-args}})"

# Sensitive Data Sources SDS2: the SQLCipher compatibility spike. Runs
# `ah-local-db`'s `sqlcipher_compat` suite (FTS5 `unicode61` + `trigram` on a
# keyed database, no plaintext in the main/WAL/SHM files with an unkeyed
# negative control, `PRAGMA key` first in the migration pool and in an
# `AnyPool` `after_connect`, unkeyed rusqlite/SQLx connections unaffected,
# `sqlcipher_export`) plus the `sqlcipher` module's unit tests, against the
# engine this platform links: CommonCrypto on macOS, vendored OpenSSL on Linux
# and Windows. Self-contained (temporary files only; no Postgres, daemon or
# AgentHarborFS), so it runs on every platform; ci.yml runs it on Linux,
# macOS and Windows. `--no-tests=fail`: a renamed suite cannot turn this into a
# run of nothing.
[positional-arguments]
test-sqlcipher-compat *args: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run {{NEXTEST_BUILD_JOBS}} -p ah-local-db --profile single --no-tests=fail --lib --test sqlcipher_compat -E "binary(sqlcipher_compat) | test(/^sqlcipher::/)"'"$({{quote-args}})"

# Sensitive Data Sources SDS2: insert, FTS5 query and open latency of the
# engine the workspace shipped before SDS2 (plain bundled SQLite) against
# SQLCipher (unkeyed and keyed) on a synthetic 10k-conversation corpus. Two
# release builds of the bench crate alone, because one build links exactly one
# SQLite; extra arguments (`--conversations N`, `--queries N`, `--opens N`,
# `--dir PATH`) go to both runs. Results are recorded in
# specs/Encrypted-Chat-History-Database.md.
[positional-arguments]
bench-sqlite-engines *args:
    cargo run --release --locked -p ah-sqlite-engine-bench -- "$@"
    cargo run --release --locked -p ah-sqlite-engine-bench --features sqlcipher -- "$@"

# Sensitive Data Sources SDS14: CPU, GPU, memory, battery and bytes per hour of
# the three screen-activity capture pipelines (accessibility snapshots on
# change, SSIM-gated keyframes plus diffs, continuous video in software and
# hardware), each replaying the same scripted hour of desktop activity in a
# fresh private GuiAssert headless session, plus a GuiAssert CLI-versus-serve
# transport probe. Writes `report-<os>-<arch>.json` and `.md` under
# `$CARGO_TARGET_DIR/screen-capture-bench` (`--out-dir` to change it) and
# removes its scratch (videos, archives) unless `--keep-artifacts`. The full
# hour per pipeline is the default; `--duration 5m` runs a shortened replay
# with the same mix, extrapolated linearly in the report (approximate: it
# underestimates content-dependent costs, so use it for tests). Linux is measured;
# other platforms report every pipeline as pending. Needs no AgentHarborFS,
# snapshot or database; never touches the operator's display. Results are
# recorded in specs/Screen-Activity-Archive.md.
[positional-arguments]
bench-screen-capture *args:
    cargo run --release --locked -p ah-screen-capture-bench -- "$@"

# The ah-cli integration suites that need only the `ah` binary nextest builds,
# python3 and the ephemeral Postgres the wrapper provides -- no namespaces, no
# cgroup delegation, no ZFS -- so they run on the generic Linux shard (ci.yml
# `test`, x86_64-linux) instead of in no workflow at all (they are outside the
# --lib shard). The three sandboxed `sub_session_reporting` tests need the real
# sandbox and run in `test-sandboxed-session-suites-linux`; the two filters are
# complements of the same expression. `--no-tests=fail`: a renamed suite cannot
# turn this into a run of nothing. Pinned by tests/agents_branch_ci_contract.py.
[positional-arguments]
test-ah-cli-integration-linux *args: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-cli --profile single --no-tests=fail --test session_report --test supervisor_notify_endpoint --test daemon_rest --test recorder_daemon_channel --test unsandboxed_stop_reaps_agent_tree --test sub_session_reporting -E "not (binary(sub_session_reporting) & test(/sandbox/))"'"$({{quote-args}})"

# The ah-cli suites that launch the real sandbox: the sandboxed
# `sub_session_reporting` tests (`ah <agent>` in the default posture),
# `connector_broker_launch` (a brokered SaaS connector session, Department SaaS
# Connectors M7d), `connector_approved_call` (an approved call's connector in a
# fresh sandbox, M7e) and `sandbox_repository_boundary` without its ZFS-only tests
# (see SANDBOX_REPOSITORY_BOUNDARY_ZFS_TESTS). They need unprivileged user
# namespaces, the systemd user bus and a writable delegated cgroup -- the
# boundary suite subdivides the cgroup it runs in rather than asking systemd for
# a scope, so `in-delegated-cgroup.sh` enters a `Delegate=yes` scope unless the
# current cgroup is already writable (an AH sandbox, a delegated scope). They
# fail, never skip, without these, so they run where ci.yml verifies them: the
# `sandbox-isolation` job (Linux).
# No `clean-ci-skipped-tests` here: it runs after `test-sandbox-isolation` in the
# same CI job, and wiping the root records would drop that step's skips before
# the job uploads them.
[positional-arguments]
test-sandboxed-session-suites-linux *args:
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" "{{root-dir}}/scripts/in-delegated-cgroup.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-cli --profile single --no-tests=fail --test sub_session_reporting --test connector_broker_launch --test connector_approved_call --test sandbox_repository_boundary -E "(binary(sub_session_reporting) & test(/sandbox/)) | binary(connector_broker_launch) | binary(connector_approved_call) | (binary(sandbox_repository_boundary) & not test(/^({{SANDBOX_REPOSITORY_BOUNDARY_ZFS_TESTS}})$/))"'"$({{quote-args}})"

# The sandboxed request capture, end to end: `ah claude` in its default sandbox
# posture, with a stand-in agent and provider, whose capture proxy runs inside the
# sandbox, delivers to the recorder outside and writes into the capture root of
# the host. The launch asks the systemd user manager for its scope and fails,
# never skips, without one, so it runs in the `sandbox-isolation` job (Linux),
# whose prerequisites verify it; the generic shard's runner has none.
# `--no-tests=fail`: a renamed test cannot turn this into a run of nothing.
# No `clean-ci-skipped-tests` here either: it would drop the earlier steps'
# skip records before the job uploads them.
[positional-arguments]
test-sandboxed-capture-linux *args:
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-command-trace-e2e-tests --profile single --no-tests=fail --test transparent_capture_ahr -E "test(=sandboxed_capture_reaches_the_recorder_through_the_notification_sink)"'"$({{quote-args}})"

# The `branch_tree` cells that need a host filesystem (a ZFS pool and this
# checkout's ah-fs-snapshots daemon, the Btrfs loop device, FUSE): the WA3b
# branch-tree shape on each provider. They fail, never skip, without their
# prerequisites (`just create-test-filesystems`,
# `just start-ah-fs-snapshots-daemon`), so only this recipe runs them, on a
# host that has them; the Git cells of the same file run anywhere.
BRANCH_TREE_HOST_FS_TESTS := "tree_deleting_a_parent_keeps_its_children_zfs|tree_deleting_a_parent_keeps_its_children_btrfs|tree_deleting_a_parent_keeps_its_children_agentharborfs_fuse|tree_deleting_a_parent_charges_its_moved_retained_snapshots_zfs|wa3b_snapshot_create_without_rest_target_captures_locally_zfs|wa3b_snapshot_create_without_rest_target_captures_locally_btrfs|wa3b_snapshot_create_without_rest_target_captures_locally_agentharborfs_fuse"

[positional-arguments]
test-branch-tree-host-fs *args: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-cli --profile single --no-tests=fail --test branch_tree -E "test(/^({{BRANCH_TREE_HOST_FS_TESTS}})$/)"'"$({{quote-args}})"

# The ZFS-only `sandbox_repository_boundary` tests, for a host with a ZFS pool
# and the ah-fs-snapshots daemon (`just create-test-filesystems`,
# `just start-ah-fs-snapshots-daemon`). CI lists these instead of running them.
# The same suite, so the same delegated cgroup (`in-delegated-cgroup.sh`).
[positional-arguments]
test-sandbox-repository-boundary-zfs *args: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" "{{root-dir}}/scripts/in-delegated-cgroup.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-cli --profile single --no-tests=fail --test sandbox_repository_boundary -E "test(/^({{SANDBOX_REPOSITORY_BOUNDARY_ZFS_TESTS}})$/)"'"$({{quote-args}})"

# One `zfs-only-test: <name>` line per test the sandbox-isolation job does not
# run. The prefix is what ci.yml selects: the recipe shell prints the dev-shell
# banner on stdout, so a consumer must not treat every line as a test name.
list-sandbox-repository-boundary-zfs-tests:
    @printf '%s\n' "{{SANDBOX_REPOSITORY_BOUNDARY_ZFS_TESTS}}" | tr '|' '\n' | sed 's/^/zfs-only-test: /'

# GOSTI2/AH1 gate `t_ah_creates_vm_via_gosti` plus the stub-level crud
# contract test and the binding's unit tests. Drives GostiOrchestrator (local
# subprocess AND `vm-harness serve`) against the Nix-pinned gosti binary on its
# deterministic mock backend. AH_REQUIRE_GOSTI_FIXTURE=1 turns a missing
# `vm-harness-fixture` into a failure instead of a recorded skip.
[positional-arguments]
test-gosti-binding *args: clean-ci-skipped-tests
    AH_REQUIRE_GOSTI_FIXTURE=1 "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-vm --profile single --test t_ah_creates_vm_via_gosti --test gosti_crud_contract --lib -E "binary(t_ah_creates_vm_via_gosti) | binary(gosti_crud_contract) | test(/^backends::gosti::/)"'"$({{quote-args}})"

# GuiAssert Desktop Substrate GA3/GA4 gate (specs/Computer-Use/GuiAssert-Substrate.md
# § Correctness gate): the `ah-desktop-guiassert` binding's unit tests and its
# contract tests against the Nix-pinned `guiassert-fixture` (CLI and
# `guiassert serve`; on Linux also the X11 scroll test against the real
# `guiassert` on a private Xvfb), the `ah-screen-activity` building blocks (the
# vision verbs, and on Linux the SDS15 capture building blocks in private
# GuiAssert headless sessions: snapshots, exclusions and their negative
# controls, an AT-SPI timeout), `ah-private-desktop` (the isolation harness
# they and the benchmark share), the SDS14 `ah-screen-capture-bench` (its unit
# tests and a 6-second `bench-screen-capture` smoke run in private GuiAssert
# headless sessions on Linux; the pending-platform report elsewhere), then
# `ah-cli`'s substrate-selection test
# (`e2e_linux_desktop_substrate_default_is_guiassert`) and the SDS15 `ah desktop
# snapshot` test (`desktop_snapshot_cli`). AH_REQUIRE_GUIASSERT_FIXTURE=1 turns a
# missing `guiassert-fixture` (or, on Linux, `guiassert` / `Xvfb` / `tesseract` /
# GTK 4) into a failure instead of a recorded skip.
#
# Unlike `test-gosti-binding` there is no ephemeral Postgres: nothing here opens
# a database, mounts AgentHarborFS or takes a snapshot — the tests spawn only the
# GuiAssert binaries (private Xvfb sessions, GTK 4 fixture apps, and `ah` with
# the mock desktop backend or a fixture AH_HOME). The run still goes through
# scripts/run-test-suite.sh, because every nextest run in this repo does (its
# resource guard refuses a bare `cargo nextest`). `ah-cli` runs in a second
# nextest invocation so only its two test binaries are built, not its whole
# integration suite. `--no-tests=fail`: a renamed test cannot turn the gate into
# a run of nothing.
[positional-arguments]
test-guiassert-binding *args: clean-ci-skipped-tests
    AH_REQUIRE_GUIASSERT_FIXTURE=1 "{{root-dir}}/scripts/run-test-suite.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run {{NEXTEST_BUILD_JOBS}} -p ah-desktop-guiassert -p ah-private-desktop -p ah-screen-activity -p ah-screen-capture-bench --profile single --no-tests=fail "$@" && CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run {{NEXTEST_BUILD_JOBS}} -p ah-cli --profile single --no-tests=fail --test desktop_substrate_selection --test desktop_snapshot_cli "$@"' bash "$@"

# Active Proxy M0 mutation gate. Run every generated semantic mutant in the
# M0 architecture contract, cost harness, fixture, and report CLI. The
# in-place mode is required while reviewing an uncommitted milestone; cargo-
# mutants restores each source file before proceeding. A missed or timed-out
# mutant is a hard failure. Compiler-invalid mutants are counted and must be
# inspected individually; the complete trace is retained below target/.
test-active-proxy-m0-mutations:
    "{{root-dir}}/scripts/run-test-suite.sh" python3 "{{root-dir}}/scripts/run-active-proxy-m0-mutations.py"

# Active Proxy M2 mutation gate: every generated mutant in crates/ah-active-proxy
# (logical items, SSE framer, provider decoders, limits, release gate), with the
# same hard-fail rules as the M0 gate. Extra arguments are passed to the runner;
# `--jobs N` runs N mutants concurrently in separate copies of the tree.
[positional-arguments]
test-active-proxy-m2-mutations *args:
    "{{root-dir}}/scripts/run-test-suite.sh" python3 "{{root-dir}}/scripts/run-active-proxy-m0-mutations.py" --scope m2 "$@"

# Build both reviewed M0 binaries, then write a create-only 20-sample native
# platform baseline. The CLI refuses to overwrite existing evidence.
active-proxy-m0-baseline output:
    cargo build --locked -p ah-active-proxy-bench --bins
    cargo run --locked -p ah-active-proxy-bench --bin active-proxy-cost-bench -- --output "{{output}}"

# TPWI M18 gate: the credential-isolation profile and the out-of-TCB credential
# broker.
#
# Four of the six named tests assert OS-level facts — two real UIDs, a denied
# cross-UID /proc read, a refused PTRACE_ATTACH, an unreachable admin socket — and
# `AH_REQUIRE_UID_ISOLATION_FIXTURE=1` turns a missing multi-UID user namespace into
# a FAILURE instead of a recorded skip, exactly as `AH_REQUIRE_GOSTI_FIXTURE=1` does
# above. This is what CI runs: a gate that silently skipped when its capability was
# missing would be worse than one that is not run at all.
#
# The walk needs `unshare`, the setuid `newuidmap`/`newgidmap` helpers, and an
# `/etc/subuid` range for the invoking user. It does NOT need root.
#
# Its filter selects `test(/credential_storage::/)`-style unit tests across
# four packages, which no `--test` list bounds, so it builds every test target
# of ah-cli on purpose (`AH_ALLOW_FULL_PACKAGE_BUILD=1`, see dev-bin/cargo's
# nextest guard); `build-rust-test-binaries` builds them anyway.
[positional-arguments]
test-tpwi-m18-credential-isolation *args: clean-ci-skipped-tests build-rust-test-binaries
    AH_ALLOW_FULL_PACKAGE_BUILD=1 AH_REQUIRE_UID_ISOLATION_FIXTURE=1 "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-credential-broker -p ah-cli -p ah-config-types -p config-core --profile single -E "package(ah-credential-broker) | binary(tpwi_m18_credential_isolation) | test(/credential_storage::/) | test(/paths::tests::/) | test(/policy_floor::tests::/)"'"$({{quote-args}})"

# M68 live dependency-first OCI cache regression. This is deliberately an
# explicit daemon-backed suite: it never skips or degrades when Docker,
# BuildKit, the preloaded Git-capable base, a build, cache reuse, or cleanup is
# unavailable. The test itself creates a unique full log under
# target/test-logs/ah-vm-recipe/live-docker/ on every invocation.
test-vm-recipe-live-docker:
    DOCKER_BUILDKIT=1 "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-vm-recipe --features live-docker-tests --test dependency_first_docker_live --profile single'

# Materialize the real production dependency context and evaluate the CI shell
# from it. Like the Docker target, this is explicit and non-skipping: missing
# Nix, an incomplete context, evaluation failure, or cleanup failure is red.
test-vm-recipe-live-nix-context:
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-vm-recipe --features live-nix-context-tests --test dependency_context_nix_live --profile single'

# ============================================================================
# Commercial platform (`platform/` submodule) Rust workspace
# ============================================================================
# The platform submodule is its own Cargo workspace, so its tests are invisible
# to `cargo nextest run --workspace` here even though this workspace compiles
# its crates as path dependencies. These recipes are the second nextest leg.
#
# They run against a REAL Postgres via scripts/with-ephemeral-postgres.sh. That
# matters: the platform's `*_pg` corpus (forced-RLS identity / billing / admin)
# uses panic-not-skip discipline, so WITHOUT a DATABASE_URL those tests skip and
# the suite is green while proving nothing. With one, a broken Postgres path
# fails the run. This is the same helper — and therefore the same gate — that
# `test-durable-ha-pg` and platform CI use.
#
# Unlike `just -f platform/Justfile test-platform-pg` (which sets
# AH_TEST_RESOURCE_GUARD=1 to bypass it), these route through
# scripts/run-test-suite.sh, so platform tests get the same RunQuota lease
# and per-worktree tmux socket as every other suite in the repo.

# Verify that missing PostgreSQL tooling cannot turn platform coverage green.
test-platform-runner:
    #!/usr/bin/env bash
    set -euo pipefail
    AH_TEST_JUST="{{just_executable()}}" python3 "{{root-dir}}/scripts/test_platform_runner.py"

# The clippy hook's dep-info workaround (scripts/hooks/clippy-lint-args.sh) and
# its detector (scripts/hooks/check-clippy-depinfo-workaround.sh): the value
# matches what the pinned toolchain records, the names to set are read from the
# target directory's dep-info (refusing names that could change the build), the
# hook takes its arguments and those names from the helper, and the detector
# stays quiet with the workaround and warns for a wrong value and for a
# dep-info that records CLIPPY_ARGS. Runs the real toolchain on a three-crate
# probe workspace whose two non-primary crates record different names.
test-clippy-depinfo-workaround:
    cd "{{root-dir}}" && python3 -m unittest -q scripts.test_check_clippy_depinfo_workaround

# Verify that every test recipe forwards its `*args` with the caller's quoting
# intact (see `quote-args` at the top of this file).
test-just-variadic-args:
    #!/usr/bin/env bash
    set -euo pipefail
    AH_TEST_JUST="{{just_executable()}}" python3 -m unittest "{{root-dir}}/scripts/test_just_variadic_args.py"
    # The filter reasoning the focused recipe's build bound rests on.
    python3 -m unittest "{{root-dir}}/scripts/test_focused_test_targets.py"

# The integration-test bundling scripts (specs/Integration-Test-Bundling.md):
# the bundler, the filterset rewriter, and the guard's translation of a
# bundled file's old binary name.
test-integration-test-bundling:
    python3 -m unittest "{{root-dir}}/scripts/test_bundle_integration_tests.py" "{{root-dir}}/scripts/test_bundled_filters.py" "{{root-dir}}/scripts/test_focused_test_targets.py"

# Shared implementation. `profile` picks the nextest profile from
# .config/nextest-platform.toml; remaining args go to nextest.
#
# `*args` reach nextest with their quoting intact (see `quote-args` at the top
# of this file), so `just test-platform -E "not binary(/_pg$/)"` works.
# `just test-platform-filter '<expr>'`, which predates that, carries the
# expression in AH_NEXTEST_FILTER_EXPR instead and expands it as a quoted array
# element below; both routes remain supported.
#
# A missing platform/ is skipped, which is right for a developer without
# submodule access but WRONG for a job that exists to run these tests: a
# checkout that silently failed to fetch the submodule would otherwise report
# success having run nothing. Anything that requires the platform sets
# AH_REQUIRE_PLATFORM=1.
#
# A filter expression narrows the run, so a stale exported
# AH_NEXTEST_FILTER_EXPR would make a suite that ran almost nothing look green;
# it is announced on stderr whenever it is in force. The database gate always
# runs: missing tooling must fail before nextest, otherwise the *_pg suites can
# return early and falsely report success.
#
# A LINE recipe (one shell command joined with `\`), not a `#!/usr/bin/env
# bash` one: a shebang recipe bypasses `set shell` (`scripts/nix-env.sh`), so
# outside the dev shell it ran without the dev shell's cargo-nextest and
# PostgreSQL (see `test-rust-package`). `"$1"` is `profile`.
[private]
[positional-arguments]
test-platform-impl profile *args:
    if [ ! -f "{{commercial-manifest}}" ]; then \
      if [ "${AH_REQUIRE_PLATFORM:-}" = "1" ]; then \
        echo "ERROR: AH_REQUIRE_PLATFORM=1 but platform/ is not checked out." >&2; \
        echo "       The submodule failed to initialize; refusing to pass vacuously." >&2; \
        exit 1; \
      fi; \
      echo "platform/ submodule not checked out — skipping commercial platform tests."; \
      echo "  run: git submodule update --init platform"; \
      exit 0; \
    fi; \
    if [ -n "${AH_NEXTEST_FILTER_EXPR:-}" ]; then \
      echo "note: platform run NARROWED by AH_NEXTEST_FILTER_EXPR=${AH_NEXTEST_FILTER_EXPR}" >&2; \
    fi; \
    exec "{{root-dir}}/scripts/run-test-suite.sh" \
      "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- \
      bash -c 'filter_args=(); if [ -n "${AH_NEXTEST_FILTER_EXPR:-}" ]; then filter_args=(-E "$AH_NEXTEST_FILTER_EXPR"); fi; CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run --manifest-path "{{commercial-manifest}}" --config-file "{{commercial-nextest-config}}" --profile {{profile}} "${filter_args[@]}"'"$(shift; {{quote-args}})"

# No-ops with a message when the submodule is absent, so it is safe to chain
# from `test-rust` in an open-source checkout.

# Run the whole commercial platform workspace test suite (against real Postgres)
[positional-arguments]
test-platform *args:
    #!/usr/bin/env bash
    set -uo pipefail
    if [ "${AH_SKIP_PLATFORM_TESTS:-}" = "1" ]; then
      echo "AH_SKIP_PLATFORM_TESTS=1 — skipping commercial platform tests."
      exit 0
    fi
    exec just test-platform-impl platform "$@"

# TPWI M27's consent-copy gate, parent half.
#
# Four of the seven user-visible surface classes the spec enumerates live in THIS
# repository: product docs, SDK examples, quick-starts and in-product
# micro-copy. The platform test
# (`ah-platform-api::tpwi_m27_consent_copy`) owns the rule and the
# platform-resident surfaces; this owns the parent-resident walk. Neither tree
# can read both in every checkout, and a gate that skips when a tree is absent
# is a false green.
#
# The prohibited phrases and the parent surface list are READ OUT of the
# platform module rather than restated, so the two walks cannot disagree about
# what they are looking for — which is the failure the whole milestone is about,
# one level up. `--self-test` calibrates the scanner on a known-present positive
# per phrase and a known-absent negative before the walk, because "found no
# violations" and "read nothing" are the same output.
#
# Exit 2 means the rule could not be read (platform absent, or the extraction
# found less than its floor); exit 1 means violations.
check-consent-copy:
    #!/usr/bin/env bash
    set -euo pipefail
    cd "{{root-dir}}"
    python3 scripts/check-consent-copy.py --self-test
    python3 scripts/check-consent-copy.py

# The embed SDK's build order, which M27 had to introduce (M14 residual 1).
#
# `@agent-harbor/embed` now DEPENDS on `@agent-harbor/embed-protocol`: the
# site-side enforcement layer calls `manifestAgreementDefects` from its own
# initialization and refuses to initialize when the consented manifest document
# and the site's declaration disagree. M14 shipped that comparison and declined
# to wire it, because wiring it needs a `package.json` dependency, a `yarn.lock`
# entry **and** this build order — `embed-protocol`'s `package.json` resolves to
# `dist/`, so `embed` cannot type-check or run until the protocol package has
# been emitted.
#
# Declared as a recipe rather than left to a `pre`-script because Yarn 4 runs no
# `pretest`/`pretypecheck` hook: an ordering that exists only in a developer's
# habit is an ordering that is not enforced.
js-libs-embed-check:
    #!/usr/bin/env bash
    set -euo pipefail
    cd "{{root-dir}}"
    # 1. The dependency, first. Its own suite also runs here, because a protocol
    #    package that does not build is the cause of every failure downstream and
    #    reading it off `embed`'s errors wastes a round.
    yarn workspace @agent-harbor/embed-protocol run build
    yarn workspace @agent-harbor/embed-protocol run typecheck:tests
    yarn workspace @agent-harbor/embed-protocol run test
    # 2. Then the dependent.
    yarn workspace @agent-harbor/embed run typecheck
    yarn workspace @agent-harbor/embed run typecheck:tests
    yarn workspace @agent-harbor/embed run test

# Re-render every artifact the platform generator writes into BOTH repositories
# and require each committed copy to be byte-identical to the render.
#
# TPWI M13 residual 2, and it is a **job rather than a test** on purpose.
#
# Three artifacts exist twice: the red-team catalog (`platform/api/…json` and
# `js-libs/embed-protocol/src/generated/redteam-catalog.ts`), the manifest
# conformance vectors (`…manifest-vectors.json` / `…manifest-vectors.ts`) and the
# pinned confusable fold table (`…manifest-fold-table.json` /
# `…manifest-fold-table.ts`). Each
# side pins its OWN copy, and a one-sided **code** edit fails on that side. What
# no single-repository test can see is a one-sided **regeneration**: the copies
# then differ, both sides stay green, and the two artifacts have silently parted.
#
# The blind spot is structural. A Rust test reading this repository's TypeScript
# breaks standalone `platform` CI, where there is no parent repository; a
# TypeScript test reading the submodule's Rust silently degrades in an open
# checkout, where `platform/` is absent — and a test that skips is a false green.
# There is no repository in which both trees are guaranteed present, so the
# comparison has to be something that either runs or does not.
#
# Hence this recipe. It is wired into exactly ONE CI job — the one that already
# checks the submodule out (`commercial-platform-pg`) — and into no other, so it
# is **absent** rather than skipped where a tree is missing. Running it with a
# tree absent is an **error**, not a pass.
#
# Why re-rendering both and comparing to the committed copies is the right check:
# one generator run writes both copies, so requiring both to match that run makes
# them consistent with each other. A regeneration that landed on one side only
# leaves the other side's committed copy different from the render, and this job
# fails.
check-cross-tree-generated-artifacts:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ ! -f "{{commercial-manifest}}" ]; then
      echo "ERROR: platform/ is not checked out, so the two copies cannot be compared." >&2
      echo "       This job exists to compare them; skipping would be a false green." >&2
      echo "       run: git submodule update --init platform" >&2
      exit 1
    fi
    if [ ! -d "{{root-dir}}/js-libs/embed-protocol" ]; then
      echo "ERROR: js-libs/embed-protocol is absent, so the parent copy cannot be compared." >&2
      exit 1
    fi
    cd "{{root-dir}}"
    # Every cross-tree generated copy, both halves of each pair.
    copies=(
      "platform/api/third-party-redteam-catalog.json"
      "platform/api/third-party-manifest-vectors.json"
      "platform/api/third-party-manifest-fold-table.json"
      "js-libs/embed-protocol/src/generated/redteam-catalog.ts"
      "js-libs/embed-protocol/src/generated/manifest-vectors.ts"
      "js-libs/embed-protocol/src/generated/manifest-fold-table.ts"
      "js-libs/embed-protocol/src/generated/manifest-screen-tables.ts"
    )
    for copy in "${copies[@]}"; do
      if [ ! -f "$copy" ]; then
        echo "ERROR: $copy is not committed. A missing copy is a divergence." >&2
        exit 1
      fi
    done
    snapshot="$(mktemp -d)"
    trap 'rm -rf "$snapshot"' EXIT
    for copy in "${copies[@]}"; do
      cp "$copy" "$snapshot/$(echo "$copy" | tr '/' '_')"
    done
    # One generator run writes every copy.
    cargo run --manifest-path "{{commercial-manifest}}" -p ah-platform-api \
      --example dump_third_party_contract -- "{{root-dir}}/platform"
    # The emitted `.ts` is rendered with JSON quoting and this repository's
    # pre-commit prettier hook rewrites it, so the comparison runs after the
    # same normalization the committed copy went through. Without this the job
    # would report drift for a reformatting difference, which is the failure
    # mode that gets a check disabled.
    # yarn reports its own errors on stdout, so a failure must print what it
    # captured; silencing stdout made a missing `yarn install` fail with no
    # message at all.
    if ! prettier_out="$(yarn prettier --write \
      js-libs/embed-protocol/src/generated/redteam-catalog.ts \
      js-libs/embed-protocol/src/generated/manifest-vectors.ts \
      js-libs/embed-protocol/src/generated/manifest-fold-table.ts \
      js-libs/embed-protocol/src/generated/manifest-screen-tables.ts 2>&1)"; then
      echo "$prettier_out" >&2
      echo "ERROR: prettier could not normalize the re-rendered .ts copies (run \`yarn install\` first)." >&2
      exit 1
    fi
    status=0
    for copy in "${copies[@]}"; do
      if ! cmp -s "$copy" "$snapshot/$(echo "$copy" | tr '/' '_')"; then
        echo "DRIFT: $copy differs from a fresh render." >&2
        diff -u "$snapshot/$(echo "$copy" | tr '/' '_')" "$copy" | head -40 >&2 || true
        status=1
      fi
    done
    if [ "$status" -ne 0 ]; then
      echo "" >&2
      echo "The two committed copies of a generated artifact have parted, or one side was" >&2
      echo "regenerated without the other. Regenerate BOTH from a workspace that has both" >&2
      echo "trees and commit them together:" >&2
      echo "  just check-cross-tree-generated-artifacts   # re-renders in place" >&2
      exit 1
    fi
    # The ledger names this check `t_redteam_catalog_copies_agree_where_both_trees_exist`
    # (TPWI M14's Verification block). It is a job rather than a `#[test]`, so
    # the name is echoed here — otherwise the only occurrence of it anywhere
    # would be the ledger entry, which is the "claim outruns the code" shape
    # this campaign keeps finding.
    echo "cross-tree generated artifacts agree (${#copies[@]} copies)"
    echo "t_redteam_catalog_copies_agree_where_both_trees_exist: passing"

# `test-rust-single` and `test-rust-package` fall through to these two, so you
# normally do not need to call them directly.

# Run one test by name in the commercial platform workspace
[positional-arguments]
test-platform-single *args:
    just test-platform-impl platform-single "$@"

# Run one commercial platform package's tests
[positional-arguments]
test-platform-package pkg *args:
    just test-platform-impl platform-single -p {{pkg}} "${@:2}"

# Alias for the recipe platform CI invokes as
# `just -f platform/Justfile test-platform-pg`, so the same gate is reachable
# from the repo root without remembering the `-f` indirection.

# Alias for `test-platform` (matches platform CI's recipe name)
[positional-arguments]
test-platform-pg *args:
    just test-platform "$@"

# Run the platform suite narrowed by ONE nextest filter expression.
#
# `filter` travels in the environment (AH_NEXTEST_FILTER_EXPR), so it reaches
# nextest as one argument. It predates the quoting fix described at
# `quote-args`, since which `just test-platform -E '<expr>'` works as well;
# this recipe is kept for the callers that use it.
#
#     just test-platform-filter 'not binary(/_pg$/)'
#     just test-platform-filter 'test(/third_party::/)' --no-capture
#
# `{{quote(filter)}}` below quotes the value for the shell that runs this line;
# the array expansion in `test-platform-impl` is what keeps it one argument all
# the way to nextest. The remaining arguments are "$@" past `filter`.
[positional-arguments]
test-platform-filter filter *args:
    #!/usr/bin/env bash
    set -uo pipefail
    export AH_NEXTEST_FILTER_EXPR={{quote(filter)}}
    exec just test-platform-impl platform "${@:2}"

# ============================================================================
# Test-In-VM — guest-isolated test execution
# ============================================================================
# M36 of the Multi-OS VM Automation Campaign. See
# `reprobuild-specs/Multi-OS-VM-Automation-Campaign.milestones.org`
# for the full rationale.
#
# THE PROBLEM. The AH test suite (just test-all and any equivalent
# workspace-wide nextest invocation) is known to lock up macOS hosts.
# Heavy parallel cargo + FUSE-heavy AgentHarborFS tests + electron e2e load
# collectively exhaust host resources to the point of unresponsiveness.
#
# THE FIX. Run the suite inside a guest VM. The `just test-in-vm` target
# wraps the M35 test-isolation harness (start a VM recipe → stream only
# VCS-tracked source and tracked dirty contents over SSH → grow and preflight
# an owned sparse runtime disk → exec inside guest → pull JUnit XML back →
# tear down). Ignored/untracked host outputs such as target/ never enter the
# guest. On Linux, AH_TEST_IN_VM_BACKEND=libvirt uses the
# local QEMU `bin/run-vm` recipe path; AH_TEST_IN_VM_PACKAGE can override
# the default package (`ah-test-guest` on aarch64 Linux,
# `ubuntu-2404-vm-with-nix-ci` on x86_64 Linux).
# Full-suite runs use a bounded 320 GiB virtual overlay and check expected
# physical growth plus host reserve before launch. A cross-process lease keyed
# by the writable filesystem prevents concurrent runs from both spending that
# reserve. AH_TEST_IN_VM_RUNTIME_ROOT can move the owned writable layers to
# another host filesystem.
#
# USAGE:
#   just test-in-vm            # Rust workspace suite, inside the guest
#   just test-in-vm agentharborfs    # one crate, inside the guest
#   just test-in-vm agentharborfs-fuse-host -- --features fuse --test cargo_like_concurrency_tests
#   just test-in-vm ah-safety-harness --disk-gib 184 \
#       --collect-artifact target/safety-harness-evidence -- --run-ignored all
#
# Harness flags go before `--` (see `ah-harness-vm-test --help`):
#   --disk-gib <N>                   virtual disk; a focused run on a host with
#                                    little free space can pass less than 320
#   --guest-closure <STORE_PATH>     copy a Nix closure into the guest (e.g. a
#                                    pinned Claude Code); tests see the paths in
#                                    AH_TEST_IN_VM_GUEST_CLOSURES
#   --collect-artifact <GUEST_PATH>  copy a guest file/dir back (relative to the
#                                    guest workspace) into
#                                    target/nextest/test-in-vm/artifacts/<vm>/
#   --artifacts-dir <PATH>           collect artifacts elsewhere
#   --safety-nonce <HEX>             fix the per-run safety nonce (default: random)
#
# SAFETY MARKER. Every run writes a fresh random nonce, root-owned and
# read-only, to /run/ah-test-in-vm/safety-nonce in the guest and exports it
# to the tests as AH_TEST_IN_VM_SAFETY_NONCE. Tests that may issue
# destructive-shaped commands (tests/safety-harness, layer 1 of
# specs/Agent-Safety-Prompts.md § Testing) refuse to run without both. The
# guest also lifts Ubuntu's AppArmor restriction on unprivileged user
# namespaces so the Agent Harbor sandbox works as the test user.
#
# OUTPUT. The harness pulls the guest's JUnit XML back to
# `target/nextest/test-in-vm/junit.xml` — the same shape every other
# `just test-*` recipe produces, so `just test-results` and CI
# consumers work unchanged.
#
# Mock mode is not a fallback for missing VM infrastructure. It is a
# harness smoke test only, requires an explicit opt-in, and writes to a
# separate JUnit path so it cannot be mistaken for AH full-suite
# verification.

# Run the AH test suite inside the M34 NixOS guest. Pass a crate name as
# the first positional arg to scope the run to one crate; omit it to run
# the workspace. Arguments after `--` are forwarded one-for-one to
# `cargo nextest run` without shell re-parsing.
[positional-arguments]
test-in-vm *args:
    #!/usr/bin/env bash
    set -euo pipefail
    backend="${AH_TEST_IN_VM_BACKEND:-}"
    backend_args=()
    backend_label="<unset>"
    case "$backend" in
        "")
            echo "[just test-in-vm] no real backend configured." >&2
            echo "[just test-in-vm] This recipe runs the AH suite in a real guest VM and never falls back to mock." >&2
            echo "[just test-in-vm] Set AH_TEST_IN_VM_BACKEND=tart or AH_TEST_IN_VM_BACKEND=libvirt when available." >&2
            echo "[just test-in-vm] For a harness smoke test only, run: just test-in-vm-smoke" >&2
            exit 6
            ;;
        mock)
            echo "[just test-in-vm] refusing AH_TEST_IN_VM_BACKEND=mock for the full-suite recipe." >&2
            echo "[just test-in-vm] Mock mode does not run the AH suite and must not write target/nextest/test-in-vm/junit.xml." >&2
            echo "[just test-in-vm] Run the explicit smoke path instead: just test-in-vm-smoke" >&2
            exit 7
            ;;
        tart|libvirt)
            backend_args=(--backend "$backend")
            backend_label="$backend"
            ;;
        *)
            echo "[just test-in-vm] unknown AH_TEST_IN_VM_BACKEND=$backend" >&2
            echo "[just test-in-vm] expected tart or libvirt; use just test-in-vm-smoke for mock." >&2
            exit 2
            ;;
    esac
    junit_dir="{{root-dir}}/target/nextest/test-in-vm"
    mkdir -p "$junit_dir"
    junit_path="$junit_dir/junit.xml"
    echo "[just test-in-vm] backend=$backend_label junit=$junit_path"
    echo "[just test-in-vm] NOTE: the AH test suite runs INSIDE the guest VM."
    cd "{{root-dir}}"
    cargo run -q -p ah-harness-vm --bin ah-harness-vm-test -- test-in-vm \
        --workspace "{{root-dir}}" \
        --junit "$junit_path" \
        "${backend_args[@]}" \
        "$@"

# Smoke-test the test-isolation harness with the in-memory mock backend.
# This does not run the AH suite and must not be counted as full-suite
# verification.
[positional-arguments]
test-in-vm-smoke *args:
    #!/usr/bin/env bash
    set -euo pipefail
    junit_dir="{{root-dir}}/target/nextest/test-in-vm-smoke"
    mkdir -p "$junit_dir"
    junit_path="$junit_dir/junit.xml"
    echo "[just test-in-vm-smoke] backend=mock junit=$junit_path"
    echo "[just test-in-vm-smoke] MOCK SMOKE ONLY: not AH full-suite verification."
    cd "{{root-dir}}"
    cargo run -q -p ah-harness-vm --bin ah-harness-vm-test -- test-in-vm \
        --workspace "{{root-dir}}" \
        --junit "$junit_path" \
        --backend mock \
        --allow-mock-smoke \
        "$@"

# Convenience aliases for the M36 verification probes — each scopes
# `just test-in-vm` to a single, named crate (matches the M36 verification
# test_name entries: just test-in-vm-agentharborfs / just test-in-vm-electron-app).
test-in-vm-agentharborfs:
    just test-in-vm agentharborfs

test-in-vm-electron-app:
    just test-in-vm electron-app

# Operator escape hatch: run the workspace test suite inside a pre-built
# Tart VM. This is the WORKING path today while ah-harness-vm's real
# backends are still landing (M37). The script syncs the worktree into
# the guest, runs `cargo nextest run --workspace` with mold + slim debug
# info, and streams output back to target/vm-tests/<timestamp>.log.
#
# Requires a one-time VM build (see scripts/run-test-suite-in-vm.sh
# header for the prereq checklist). Forward extra args to nextest after
# `--`, e.g.  just test-in-vm-tart -- -p ah-tui --no-fail-fast
[positional-arguments]
test-in-vm-tart *args:
    ./scripts/run-test-suite-in-vm.sh "$@"

# ============================================================================
# M15 — Tart + Incus local substrate lane (macOS-runnable container harness)
# ============================================================================
# See `milestones/Task-Resource-Management.milestones.org §M15` and
# `tests/m15-tart-incus/README.md`.
#
# The `ah-m15-substrate` crate exposes ONE portable Incus-container API
# (`IncusSubstrate`) that drives Incus OS containers identically on
# macOS-via-Tart and on Linux CI. These targets front-end the binary's
# up/status/down/selftest subcommands so the Incus-host guest can be brought
# up idempotently, inspected, and torn down.
#
#   just m15-substrate-up        # boot/verify the substrate (idempotent)
#   just m15-substrate-status    # show detected substrate + harness containers
#   just m15-substrate-selftest  # create/exec/destroy a container + leak scan
#   just m15-substrate-down      # teardown guest + containers, then leak-scan
#
# Exit code 78 == "no substrate on this host" (clean skip). On a
# vm-harness workstation where TART_HOME is root-owned, prefix with
# `sudo env "PATH=$PATH" TART_HOME=$TART_HOME` (see the README).

m15-substrate-up:
    cargo run -q -p ah-m15-substrate --bin ah-m15-substrate -- up

m15-substrate-status:
    cargo run -q -p ah-m15-substrate --bin ah-m15-substrate -- status

m15-substrate-selftest:
    cargo run -q -p ah-m15-substrate --bin ah-m15-substrate -- selftest

m15-substrate-down:
    cargo run -q -p ah-m15-substrate --bin ah-m15-substrate -- down

# Bring a macOS Tart VM to a state where the workspace's full test
# suite can run (FSKit deployed, agentharborfs-daemon up, helper bins built,
# workspace pre-compiled at HEAD). Implements the 3-stage Docker-style
# cache model documented in `ah-lib/skills/Onboard-Project-VM.md`:
#
#   Stage 1 (toolchain)        per-developer-machine, rarely changes
#   Stage 2 (project)          per-flake.lock + extension-build recipes
#   Stage 3 (starting point)   per-commit, frequent
#
# Each stage produces a Tart snapshot. Re-runs resume from the deepest
# cached snapshot; only invalidated stages re-execute.
#
# Inputs (from ~/.config/agent-harbor-dev/env):
#   CODESIGN_IDENTITY            SHA-1 of your Apple Development cert
#   APPLE_PROVISIONING_PROFILE   name of your .provisionprofile (default Agent_Harbor_Development)
#
# Examples:
#   just prepare-dev-vm                          # full prep, clean starting point
#   just prepare-dev-vm stage="toolchain"        # only Stage 1
#   just prepare-dev-vm "--dirty"                # requires AH_WORKSPACE_DELTA_APPLIED=1
#   just prepare-dev-vm "--rebuild-from project" # force re-do of Stages 2-3
prepare-dev-vm *args:
    ./scripts/dev-vm/prepare.sh {{args}}

# Validate the test-isolation plan without spawning any backend. Use
# this to check your --vcpus / --ram-mib / --workspace combinations
# before kicking off a real run.
[positional-arguments]
test-in-vm-dry-run *args:
    cargo run -q -p ah-harness-vm --bin ah-harness-vm-test -- test-in-vm --dry-run "$@"

# `just test` is what people type. Point it at the aggregate rather than
# leaving it an "unknown recipe" error, so the obvious command runs the
# workspace suite instead of nothing.
alias test := test-all

# Broad compatibility alias. Prefer invoking the concrete suite target
# directly during development (`just test-rust`, `just test-typescript`,
# `just webui-test-all`, `just electron-test-all`, etc.) so the command's
# scope is explicit.
[positional-arguments]
test-all *args:
    #!/usr/bin/env bash
    set -euo pipefail
    cat >&2 <<'WARN'
    =======================================================================
    WARNING: 'just test-all' runs the FULL AH workspace test suite on the
    HOST. This has been known to lock up macOS developer machines (heavy
    parallel cargo + FUSE-heavy AgentHarborFS tests + electron e2e load).
    The recommended way to run the heavy suite is:
        just test-in-vm-tart       (working today, Tart-based escape hatch)
        just test-in-vm            (NixOS-backed harness; requires a real
                                    backend, never implicit mock mode)
    Both execute the suite INSIDE a guest VM so a runaway linker or
    leaked FUSE mount cannot OOM-kill the host. The Tart path streams
    output to target/vm-tests/<timestamp>.log; the harness path drops
    JUnit XML at target/nextest/test-in-vm/junit.xml.
    If you are running this from a CI worker that ALREADY isolates the
    test run (its own container, VM, or runner sandbox), set
    AH_TEST_ALL_ACK=1 in the environment to skip this warning.
    Otherwise, press Ctrl-C in the next 5 seconds to abort.
    =======================================================================
    WARN
    if [ "${AH_TEST_ALL_ACK:-0}" != "1" ]; then sleep 5; fi
    # TypeScript first. It is the cheap half (minutes, no FUSE, no linker), so
    # a broken TS suite surfaces before the Rust leg rather than an hour after
    # it. This recipe's arguments are a nextest filter expression and mean
    # nothing to vitest, so they go only to test-rust.
    just test-typescript
    just test-rust "$@"

# Run the local Linux-verifiable nFPM activation contract tests for M3.
test-native-linux-nfpm-activation:
    just test-rust-package ah-activation-store --test m3_native_linux_nfpm_activation

# Run the Docker-backed DEB package-manager upgrade proof for M3.
test-native-linux-deb-upgrade:
    ./tests/native-linux-package-upgrade/run-deb-upgrade-test.sh

# Build and validate a Linux-only Ubuntu Incus prepared base snapshot for the DEB workload.
test-incus-deb-package-base:
    @./tests/native-linux-package-upgrade/prepare-incus-deb-package-base.sh

# Run the Incus-backed DEB/apt package-manager upgrade proof for M6.
test-incus-native-linux-deb-upgrade:
    @./tests/native-linux-package-upgrade/run-incus-deb-upgrade-test.sh

# Build and validate a Linux-only Rocky/RHEL-family Incus prepared base snapshot for the RPM workload.
test-incus-rpm-package-base:
    @./tests/native-linux-package-upgrade/prepare-incus-rpm-package-base.sh

# Run the Incus-backed RPM/dnf package-manager upgrade proof for M6.
test-incus-native-linux-rpm-upgrade:
    @./tests/native-linux-package-upgrade/run-incus-rpm-upgrade-test.sh

# Run the Incus-backed DEB/apt rollback fault-injection proof for M6.
test-incus-native-linux-deb-rollback-upgrade:
    @./tests/native-linux-package-upgrade/run-incus-deb-rollback-upgrade-test.sh

# Run the Incus-backed DEB/apt post-takeover publication-failure rollback proof for M6.
test-incus-native-linux-deb-post-takeover-rollback-upgrade:
    @AH_INCUS_DEB_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_INCUS_DEB_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=incus-native-linux-deb-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-incus-deb-rollback-upgrade-test.sh

# Run the Incus-backed RPM/dnf rollback fault-injection proof for M6.
test-incus-native-linux-rpm-rollback-upgrade:
    @./tests/native-linux-package-upgrade/run-incus-rpm-rollback-upgrade-test.sh

# Run the Incus-backed RPM/dnf post-takeover publication-failure rollback proof for M6.
test-incus-native-linux-rpm-post-takeover-rollback-upgrade:
    @AH_INCUS_RPM_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_INCUS_RPM_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=incus-native-linux-rpm-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-incus-rpm-rollback-upgrade-test.sh

# Build and validate a Linux-only Alpine Incus prepared base snapshot for the APK workload.
test-incus-apk-package-base:
    @./tests/native-linux-package-upgrade/prepare-incus-apk-package-base.sh

# Run the Incus-backed APK/apk package-manager upgrade proof for M6.
test-incus-native-linux-apk-upgrade:
    @./tests/native-linux-package-upgrade/run-incus-apk-upgrade-test.sh

# Run the Incus-backed APK/apk before-adoption rollback proof (live runner of an unsupported protocol) for M6.
test-incus-native-linux-apk-rollback-upgrade:
    @./tests/native-linux-package-upgrade/run-incus-apk-rollback-upgrade-test.sh

# Run the Incus-backed APK/apk post-takeover publication-failure rollback proof for M6.
test-incus-native-linux-apk-post-takeover-rollback-upgrade:
    @AH_INCUS_APK_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_INCUS_APK_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=incus-native-linux-apk-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-incus-apk-rollback-upgrade-test.sh

# Build and validate a Linux-only Arch Incus prepared base snapshot for the Pacman workload.
test-incus-pacman-package-base:
    @./tests/native-linux-package-upgrade/prepare-incus-pacman-package-base.sh

# Run the Incus-backed Pacman/Arch package-manager upgrade proof for M6.
test-incus-native-linux-pacman-upgrade:
    @./tests/native-linux-package-upgrade/run-incus-pacman-upgrade-test.sh

# Run the Incus-backed Pacman/Arch before-adoption rollback fault-injection proof for M6.
test-incus-native-linux-pacman-rollback-upgrade:
    @./tests/native-linux-package-upgrade/run-incus-pacman-rollback-upgrade-test.sh

# Run the Incus-backed Pacman/Arch post-takeover publication-failure rollback proof for M6.
test-incus-native-linux-pacman-post-takeover-rollback-upgrade:
    @AH_INCUS_PACMAN_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_INCUS_PACMAN_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=incus-native-linux-pacman-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-incus-pacman-rollback-upgrade-test.sh

# Run the Docker-backed DEB/apt package-manager rollback fault-injection proof.
test-native-linux-deb-rollback-upgrade:
    ./tests/native-linux-package-upgrade/run-deb-rollback-upgrade-test.sh

# Run the Docker-backed DEB/apt post-takeover publication-failure rollback proof.
test-native-linux-deb-post-takeover-rollback-upgrade:
    AH_DEB_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_DEB_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=native-linux-deb-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-deb-rollback-upgrade-test.sh

# Run the Docker-backed DEB package-manager upgrade proof for native AI tools.
test-native-linux-deb-ai-tools-upgrade:
    ./tests/native-linux-package-upgrade/run-deb-ai-tools-upgrade-test.sh

# Run the Docker-backed DEB/apt rollback fault-injection proof for native AI tools.
test-native-linux-deb-ai-tools-rollback-upgrade:
    ./tests/native-linux-package-upgrade/run-deb-ai-tools-rollback-upgrade-test.sh

# Run the Docker-backed DEB/apt AI-tools post-takeover publication-failure rollback proof.
test-native-linux-deb-ai-tools-post-takeover-rollback-upgrade:
    AH_DEB_AI_TOOLS_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_DEB_AI_TOOLS_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=native-linux-deb-ai-tools-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-deb-ai-tools-rollback-upgrade-test.sh

# Run the Docker-backed RPM/dnf package-manager upgrade proof for M3.
test-native-linux-rpm-upgrade:
    ./tests/native-linux-package-upgrade/run-rpm-upgrade-test.sh

# Run the Docker-backed RPM/dnf package-manager rollback fault-injection proof.
test-native-linux-rpm-rollback-upgrade:
    ./tests/native-linux-package-upgrade/run-rpm-rollback-upgrade-test.sh

# Run the Docker-backed RPM/dnf post-takeover publication-failure rollback proof.
test-native-linux-rpm-post-takeover-rollback-upgrade:
    AH_RPM_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_RPM_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=native-linux-rpm-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-rpm-rollback-upgrade-test.sh

# Run the Docker-backed RPM/dnf package-manager upgrade proof for native AI tools.
test-native-linux-rpm-ai-tools-upgrade:
    ./tests/native-linux-package-upgrade/run-rpm-ai-tools-upgrade-test.sh

# Run the Docker-backed RPM/dnf rollback fault-injection proof for native AI tools.
test-native-linux-rpm-ai-tools-rollback-upgrade:
    ./tests/native-linux-package-upgrade/run-rpm-ai-tools-rollback-upgrade-test.sh

# Run the Docker-backed RPM/dnf AI-tools post-takeover publication-failure rollback proof.
test-native-linux-rpm-ai-tools-post-takeover-rollback-upgrade:
    AH_RPM_AI_TOOLS_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_RPM_AI_TOOLS_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=native-linux-rpm-ai-tools-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-rpm-ai-tools-rollback-upgrade-test.sh

# Run the Docker-backed APK package-manager upgrade proof for M3.
test-native-linux-apk-upgrade:
    ./tests/native-linux-package-upgrade/run-apk-upgrade-test.sh

# Run the Docker-backed APK/apk package-manager rollback fault-injection proof.
test-native-linux-apk-rollback-upgrade:
    ./tests/native-linux-package-upgrade/run-apk-rollback-upgrade-test.sh

# Run the Docker-backed APK/apk post-takeover publication-failure rollback proof.
test-native-linux-apk-post-takeover-rollback-upgrade:
    AH_APK_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_APK_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=native-linux-apk-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-apk-rollback-upgrade-test.sh

# Run the Docker-backed APK package-manager upgrade proof for native AI tools.
test-native-linux-apk-ai-tools-upgrade:
    ./tests/native-linux-package-upgrade/run-apk-ai-tools-upgrade-test.sh

# Run the Docker-backed APK/apk rollback fault-injection proof for native AI tools.
test-native-linux-apk-ai-tools-rollback-upgrade:
    ./tests/native-linux-package-upgrade/run-apk-ai-tools-rollback-upgrade-test.sh

# Run the Docker-backed APK/apk AI-tools post-takeover publication-failure rollback proof.
test-native-linux-apk-ai-tools-post-takeover-rollback-upgrade:
    AH_APK_AI_TOOLS_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_APK_AI_TOOLS_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=native-linux-apk-ai-tools-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-apk-ai-tools-rollback-upgrade-test.sh

# Run the Docker-backed Pacman package-manager upgrade proof for M3.
test-native-linux-pacman-upgrade:
    ./tests/native-linux-package-upgrade/run-pacman-upgrade-test.sh

# Run the Docker-backed Pacman package-manager rollback fault-injection proof.
test-native-linux-pacman-rollback-upgrade:
    ./tests/native-linux-package-upgrade/run-pacman-rollback-upgrade-test.sh

# Run the Docker-backed Pacman/Arch post-takeover publication-failure rollback proof.
test-native-linux-pacman-post-takeover-rollback-upgrade:
    AH_PACMAN_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_PACMAN_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=native-linux-pacman-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-pacman-rollback-upgrade-test.sh

# Run the Docker-backed Pacman package-manager upgrade proof for native AI tools.
test-native-linux-pacman-ai-tools-upgrade:
    ./tests/native-linux-package-upgrade/run-pacman-ai-tools-upgrade-test.sh

# Run the Docker-backed Pacman/Arch rollback fault-injection proof for native AI tools.
test-native-linux-pacman-ai-tools-rollback-upgrade:
    ./tests/native-linux-package-upgrade/run-pacman-ai-tools-rollback-upgrade-test.sh

# Run the Docker-backed Pacman/Arch AI-tools post-takeover publication-failure rollback proof.
test-native-linux-pacman-ai-tools-post-takeover-rollback-upgrade:
    AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication \
    AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_EVIDENCE_NAMESPACE=native-linux-pacman-ai-tools-post-takeover-rollback-upgrade \
    ./tests/native-linux-package-upgrade/run-pacman-ai-tools-rollback-upgrade-test.sh

# Validate that the native-package upgrade harnesses and the package install
# checks install agent-harbor with its two components, not the retired
# CLI-only package, and that their expanded nFPM configs build (BPP-M2p).
test-native-linux-package-upgrade-harnesses:
    @python3 "{{root-dir}}/tests/native_linux_package_upgrade_harness_test.py"

# Run the Linux-only Docker package-upgrade matrix over native package proofs.
test-native-linux-package-upgrade-matrix:
    @./tests/native-linux-package-upgrade/run-linux-native-package-matrix.sh

# Build and validate Docker prepared base images for native Linux package proofs.
test-native-linux-package-base-images:
    @./tests/native-linux-package-upgrade/prepare-linux-native-package-base-images.sh --validate

# Run the native Linux package matrix against prepared Docker base images.
test-native-linux-package-prepared-matrix:
    @./tests/native-linux-package-upgrade/run-linux-native-package-prepared-matrix.sh

# Run the Docker/Linux evidence-bundle gate over fresh prepared package matrix evidence.
test-native-linux-package-evidence-gate:
    @./tests/native-linux-package-upgrade/run-linux-native-package-evidence-gate.sh

# Run the Linux-only Docker rollback matrix over native package proofs.
test-native-linux-package-rollback-matrix:
    @./tests/native-linux-package-upgrade/run-linux-native-package-rollback-matrix.sh

# Run the Linux-only Docker post-takeover rollback matrix over native package proofs.
test-native-linux-package-post-takeover-rollback-matrix:
    @./tests/native-linux-package-upgrade/run-linux-native-package-post-takeover-rollback-matrix.sh

# Run the native Linux rollback matrix against prepared Docker base images.
test-native-linux-package-prepared-rollback-matrix:
    @./tests/native-linux-package-upgrade/run-linux-native-package-prepared-rollback-matrix.sh

# Run the fast fixture-backed evidence-export self-test for prepared matrix wrappers.
test-native-linux-package-prepared-matrix-evidence-export:
    @./tests/native-linux-package-upgrade/run-linux-native-package-prepared-matrix-evidence-export-test.sh

# Run the fast fixture-backed evidence-export self-test for raw matrix wrappers.
test-native-linux-package-raw-matrix-evidence-export:
    @./tests/native-linux-package-upgrade/run-linux-native-package-raw-matrix-evidence-export-test.sh

# Run the Docker/Linux rollback evidence-bundle gate over fresh prepared package rollback matrix evidence.
test-native-linux-package-rollback-evidence-gate:
    @./tests/native-linux-package-upgrade/run-linux-native-package-rollback-evidence-gate.sh

# Run the fast fixture-backed post-takeover rollback evidence gate self-test.
test-native-linux-package-post-takeover-rollback-evidence-gate-self-test:
    @./tests/native-linux-package-upgrade/run-linux-native-package-post-takeover-rollback-evidence-gate-self-test.sh

# Run the Docker/Linux post-takeover rollback evidence gate over fresh package-manager proof evidence.
test-native-linux-package-post-takeover-rollback-evidence-gate:
    @./tests/native-linux-package-upgrade/run-linux-native-package-post-takeover-rollback-evidence-gate.sh

# Run the process-safe prepared guest lease helper integration test.
test-prepared-guest-leases:
    @./tests/prepared-guest-leases/run-prepared-guest-lease-test.sh

# Run the evidence-gated prepared guest lease maintenance integration test.
test-prepared-guest-lease-maintenance:
    @./tests/prepared-guest-leases/run-prepared-guest-lease-maintenance-test.sh

# Run the prepared guest capability/inventory contract validator.
test-prepared-guest-capabilities:
    @./tests/prepared-guest-capabilities/run-prepared-guest-capabilities-test.sh

# Run the Docker-only prepared guest lifecycle proof over prepared base images.
test-prepared-docker-guest-lifecycle:
    @./tests/prepared-docker-guests/run-prepared-docker-guest-lifecycle-test.sh

# Run the Linux-only Incus prepared guest lifecycle proof over a local cached image.
test-prepared-incus-guest-lifecycle:
    @./tests/prepared-incus-guests/run-prepared-incus-guest-lifecycle-test.sh

# Build and validate a Linux-only Incus prepared snapshot from a local cached image.
test-prepared-incus-snapshot-recipe:
    @./tests/prepared-incus-guests/prepare-prepared-incus-snapshot.sh --validate

# Run the Linux-only portable tarball side-by-side activation proof.
test-portable-linux-tarball-upgrade:
    @./tests/portable-linux-upgrade/run-portable-tarball-upgrade-test.sh

# Run the Linux-only portable evidence-bundle gate over a fresh Docker proof.
test-portable-linux-evidence-gate:
    @./tests/portable-linux-upgrade/run-portable-linux-evidence-gate.sh

# Validate completed Linux package-activation coverage evidence in release or developer mode.
[positional-arguments]
test-linux-package-activation-gate *args:
    @./tests/package-activation-gate/run-linux-package-activation-gate.sh "$@"

# Run fast fixture-backed policy tests for the Linux package-activation gate.
test-linux-package-activation-gate-self-test:
    @./tests/package-activation-gate/run-linux-package-activation-gate.sh --self-test

# Validate top-level package activation release-gate evidence summaries.
[positional-arguments]
test-package-activation-release-gate *args:
    @./tests/package-release-gate/run-package-activation-release-gate.sh "$@"

# Run fast fixture-backed policy tests for the package activation release gate.
test-package-activation-release-gate-self-test:
    @./tests/package-release-gate/run-package-activation-release-gate.sh --self-test

# Run the Linux-verifiable package/prepared harness log hygiene gate.
test-package-test-log-hygiene:
    @./tests/package-test-log-hygiene/run-package-test-log-hygiene-test.sh

# Download and validate local voice model caches.
voice-models *args:
    python3 "{{root-dir}}/scripts/provision-voice-local-models.py" {{args}}

# Get a Gemini API key for the voice PoC's cloud talker (VMP-M8), verify it
# and seal it into metacraft-labs/infra's dev-credentials set
# agent-harbor-voice with infra's sealing script ($MCL_INFRA_DIR, default
# ~/m/dev/infra; FORCE=1 replaces an existing seal). The .age file it writes
# must then be committed to infra by a pull request into live; once that and
# ~/dotfiles have landed, home-switch deploys it to
# ~/.config/metacraft/dev-credentials/agent-harbor-voice/gemini-api-key,
# where PoC/voice-mode/keys/with-gemini-key reads it for the bench.
# `--store local-file` writes that file directly instead. Two routes: gcloud
# (reuses the key it made before, or creates one after showing the account
# and project and asking) or Google AI Studio's key page; see
# PoC/voice-mode/keys/README.md and `--help` for the exit statuses. Run it
# from a terminal: a pasted key is read with hidden input.
#
# A shebang recipe, so it bypasses `set shell` (scripts/nix-env.sh) on
# purpose: it needs only bash, curl, the operator's own gcloud and infra's
# sealing script with its tools (age, jq, nix-instantiate), and entering the repository's dev shell could start a long
# Nix build before the operator is even asked anything.
[doc("Get, verify and seal the voice PoC's Gemini API key (VMP-M8)")]
[positional-arguments]
voice-gemini-key-setup *args:
    #!/usr/bin/env bash
    exec "{{root-dir}}/PoC/voice-mode/keys/gemini-key-setup" "$@"

# Generate sample WAVs for configured local TTS backends.
voice-samples config="configs/voice/local-models.toml" output-dir=".ah/voice-samples" *args:
    cargo run -p ah-cli --bin ah -- voice samples --config "{{root-dir}}/{{config}}" --output-dir "{{root-dir}}/{{output-dir}}" {{args}}

# Run the real local TTS-to-ASR loop against provisioned Piper and Whisper models.
# The nextest `-E` filterset uses `(` and `/` which a shell parses as syntax if
# the argument is ever re-evaluated as a script. The previous form wrapped the
# command in `bash -c '... -E "test(...)" ...'`; the inner double quotes were
# stripped by the windows-shell -> `repro exec -- bash` -> run-test-suite.sh
# -> `bash -c` layering, leaving a bare `test(...)` that bash rejected with
# "syntax error near unexpected token `('". The fix: drop the `bash -c` wrapper
# entirely and pass the command to run-test-suite.sh as plain argv via `env`
# (run-test-suite.sh execs "$@" directly). The single-quoted filterset is then
# parsed by exactly one shell as a single literal word and handed to nextest
# as one argv element — it is never re-parsed as a script, so the parens are
# safe. `env` carries the CI_SKIP_TRACKER and cargo-debug env vars.
[positional-arguments]
test-voice-local-models *args:
    python3 "{{root-dir}}/scripts/provision-voice-local-models.py" --profile real-loop
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-voice --features local-whisper --profile single -E 'test(/provisioned_real_loop_model_cache_is_complete|local_piper_tts_audio_is_recognized_by_local_whisper/)' "$@"

# Run TUI in-process harness tests (fast, parallelizable)
# Exercises the render→hit-test→click cycle via DashboardTestHarness
[positional-arguments]
test-tui-harness *args: build-rust-test-binaries
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run --test event_loop_harness_tests -p ah-tui "$@"

# Run TUI PTY-level integration tests (slow, spawns real processes)
# The mock-tui-dashboard binary is built as part of build-rust-test-binaries.
[positional-arguments]
test-tui-integration *args: build-rust-test-binaries
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run --test dashboard_integration_tests -p ah-tui "$@"
# Run Rust tests with verbose output
[positional-arguments]
test-rust-verbose *args: clean-ci-skipped-tests build-loop-driver build-rust-test-binaries
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/rust-test-binary-env.sh" "{{root-dir}}/scripts/xvfb-run-test.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" AH_TEST_OUTER_CARGO_SELECTION="{{RUST_TEST_SELECTOR_PLATFORM}} {{RUST_TEST_EXCLUDES_PLATFORM}}" {{CARGO_DEBUG_ENV}} cargo nextest run {{NEXTEST_BUILD_JOBS}} {{RUST_TEST_SELECTOR_PLATFORM}} {{RUST_TEST_EXCLUDES_PLATFORM}} --verbose'"$({{quote-args}})"'; status=$?; "{{root-dir}}/scripts/collect-skipped-tests.sh" --format=text 2>/dev/null || true; exit $status'

# Run Rust tests with sharding (for CI parallelization)
# Usage: just test-rust-shard <shard> <total>
# Example: just test-rust-shard 1 3  (runs shard 1 of 3)
# NOTE: For sharded CI, don't clean skipped tests here - clean once at start of CI run
# `build-loop-driver`: the full workspace includes the suites that drive the real
# `ah review`, which runs the compiled ah-lib loop.
[positional-arguments]
test-rust-shard shard total *args: build-loop-driver build-rust-test-binaries
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/rust-test-binary-env.sh" "{{root-dir}}/scripts/xvfb-run-test.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" AH_TEST_OUTER_CARGO_SELECTION="{{RUST_TEST_SELECTOR_PLATFORM}} {{RUST_TEST_EXCLUDES_PLATFORM}}" {{CARGO_DEBUG_ENV}} cargo nextest run {{NEXTEST_BUILD_JOBS}} {{RUST_TEST_SELECTOR_PLATFORM}} {{RUST_TEST_EXCLUDES_PLATFORM}} --partition hash:{{shard}}/{{total}}'"$(shift 2; {{quote-args}})"

# Run the library-unit baseline used by generic PR workers. The complete
# workspace suite also contains real-agent, VM, remote-SSH, editor, and
# host-service integration tests; those require capability-specific runners and
# workflows. Unlike test-rust-shard, this target intentionally does not build
# the global helper-binary set because library-unit tests must not depend on it.
# It does build `build-rust-unit-test-binaries` — the two product binaries the
# `--lib` corpus actually resolves from the target directory. That is the narrow
# complement of the rule above, not a retreat from it: the alternative is a gate
# in which `ah-cli`'s private-review projection and `agentharborfs`'s FUSE-host
# discovery report a missing artifact as a product regression.
#
# It DOES route through `scripts/with-ephemeral-postgres.sh`, like every other
# canonical test target here (`test-rust`, `test-rust-single`,
# `test-rust-package`, `test-rust-package-focused`, `test-rust-rerun-failed`,
# the `test-platform*` legs and `test-durable-ha-pg`). "Library-unit" is a
# statement about not depending on separately built product BINARIES, not a
# claim that the unit corpus is Postgres-free: `--lib` tests such as
# `ah-local-db`'s `models::starting_point_store_tests` /
# `session_delivery_operations::tests` hold real-Postgres proofs. Those follow the repo's
# panic-not-skip discipline, so WITHOUT a DATABASE_URL they do not quietly skip
# — they fail the shard with "must provide an ephemeral PostgreSQL". Providing
# the cluster is the prerequisite this target owes them; the helper is also
# fail-closed (it exits 1 when `initdb`/`pg_ctl`/`createdb`/`psql` are absent)
# so a runner that loses its Postgres toolchain reports that instead of
# silently proving nothing.
#
# That list USED to name `ah-admin-api`'s `request_role_pg_tests` as a third
# such proof. It is no longer reachable from here at all: the crate moved to the
# commercial workspace in phase 3 of the parent -> platform dependency
# inversion, and `--workspace` here means THIS workspace. Its replacement is the
# REQUIRED `commercial-platform-pg` job in .github/workflows/ci.yml, which runs
# `just test-platform` — a whole-workspace platform run against a real server,
# so a crate added to `platform/Cargo.toml`'s members is picked up there with no
# further edit. Removing the mention rather than leaving it is the point: a
# comment that claims a gate covers a fixture it cannot reach is how the
# coverage gap survives review.
[positional-arguments]
test-rust-unit-shard shard total *args: build-rust-unit-test-binaries
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" "{{root-dir}}/scripts/xvfb-run-test.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run {{NEXTEST_BUILD_JOBS}} {{RUST_TEST_SELECTOR_PLATFORM}} {{RUST_TEST_EXCLUDES_PLATFORM}} {{RUST_TEST_UNIT_EXCLUDES}} --lib -E "{{RUST_TEST_UNIT_FILTER}}" --partition hash:{{shard}}/{{total}}'"$(shift 2; {{quote-args}})"

# Run ACP client-focused tests (Milestone 1 scaffold)
test-acp-client:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-agents -E 'test(acp_client)'

# Run anti-halting v1 acceptance tests (M37)
# This is the final gate for enabling anti-halting by default.
test-anti-halting-v1-acceptance:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p anti-halting-v1-acceptance --verbose

# Run LLM API Proxy E2E integration tests (M21-M26)
# These tests verify OpenCode (ACP agent) works correctly with the LLM API Proxy
test-llm-proxy-e2e:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p acp-client-runs-scenario -E 'test(/^e2e_live_/)'

# Run the Linux-local installed-version activation proof with real ACP adapters
test-installed-version-real-adapter-activation:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p acp-client-runs-scenario --profile single --test deployed_version_real_adapter_activation -E 'test(e2e_linux_local_installed_version_real_acp_adapters_survive_activation)'

# Run all LLM API Proxy integration tests (unit tests + E2E)
test-llm-proxy-all:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p acp-client-runs-scenario

# Refresh the canonical agent-request fixtures (agent-requests/{agent}/{version}/tools.json).
#
# Replays the recorded-request corpus
# (crates/llm-api-proxy/tests/fixtures/recorded-agent-requests) through the same
# canonicalization the runtime capture path uses, rewriting each tools.json ONLY
# when its tool definitions materially changed. No provider calls — safe in CI;
# a clean tree afterwards means every fixture is up to date. Capturing new
# requests from a live agent stays manual/opt-in (see agent-requests/README.md).
capture-agent-request-fixtures:
    {{CARGO_DEBUG_ENV}} cargo run -p llm-api-proxy --bin capture-agent-request-fixtures -- \
        --corpus "{{root-dir}}/crates/llm-api-proxy/tests/fixtures/recorded-agent-requests" \
        --out "{{root-dir}}/agent-requests"

# Enabled-Practices EP3: refresh the pinned snapshot of the Metacraft branching
# policy (fixtures/metacraft-branching-policy/) from a metacraft-dev-guidelines
# checkout on `latest`, rewriting SOURCE.toml (repository URL, branch, commit,
# SHA-256 per file). Refuses a dirty or non-`latest` checkout. The
# agents-branch-workflow practice's agreement test reads only the snapshot, so a
# refresh is a reviewed change: a policy change fails that test until the
# practice's fragment follows it (specs/Enabled-Practices.md, "Branching
# practices").
[doc('Refresh fixtures/metacraft-branching-policy from a metacraft-dev-guidelines checkout on latest')]
[positional-arguments]
refresh-branching-policy-snapshot checkout="../metacraft-dev-guidelines":
    "{{root-dir}}/scripts/refresh-branching-policy-snapshot.sh" "$1"

# Multi-Version-Agent-Compatibility M5: canonicalise the recorded tool
# definitions of one specific agent version into
# agent-requests/<tool>/<version>/tools.json.
#
# This is a single-fixture replay through the ONE corpus-refresh tool
# (`capture-agent-request-fixtures`), which canonicalises the recorded corpus
# entry at
# crates/llm-api-proxy/tests/fixtures/recorded-agent-requests/<tool>/<version>/
# request.json into the git-tracked archive. Idempotent: two consecutive runs
# against the same input produce byte-identical output. When no request body
# exists yet, capture one first (see docs/contributors/recording-agent-archives.md).
[doc('Record a per-version agent-requests archive: just record-agent-archive <tool> <version>')]
record-agent-archive tool version:
    {{CARGO_DEBUG_ENV}} cargo run -p llm-api-proxy --bin capture-agent-request-fixtures -- \
        --corpus "{{root-dir}}/crates/llm-api-proxy/tests/fixtures/recorded-agent-requests" \
        --out "{{root-dir}}/agent-requests" \
        --agent "{{tool}}" --version "{{version}}"

# Multi-Version-Agent-Compatibility M5: CAPTURE the recorded request bodies a
# `record-agent-archive` replay needs, by driving the real per-version agent
# binaries through the session_file_ahr_agreement harness against the mock LLM
# backend. No provider credentials: the agent talks to the mock, which is what
# makes this reproducible for every agent the harness supports (opencode,
# goose, gemini, qwen, copilot, amp, grok).
#
# With no versions, captures every in-window version the Nix matrix builds for
# this platform, then runs the change-point projection over the whole window.
#
# Routed through run-test-suite.sh — NOT bare cargo. The capture runs the full
# agreement suite per version, so it needs the per-worktree tmux socket and the
# RunQuota lease exactly as much as any other test run; the script refuses to start
# otherwise. The wrapper also makes the capture mark itself
# (AH_AGENT_ARCHIVE_CAPTURE), which is what roots the agent workspace outside
# $HOME so the recording cannot pick up personal instruction files — see
# docs/contributors/recording-agent-archives.md.
[doc('Capture recorded request bodies for an agent: just capture-agent-archive <agent> [version...]')]
capture-agent-archive agent *versions: clean-ci-skipped-tests
    "{{root-dir}}/scripts/run-test-suite.sh" \
        "{{root-dir}}/scripts/capture-agent-archives.sh" {{agent}} {{versions}}

# ── Windows Sandbox Test Targets ──────────────────────────────────────
# These targets exercise the Windows sandbox stack specifically.
# They can run on any Windows dev machine — no admin/elevation required.
#
# Test tiers:
#   smoke       — Fast (~30s): launch, hooks, basic FS/net/proc isolation
#   integration — Comprehensive (~2min): smoke + approval, network, resource,
#                 cache, token tests, residue scan, and path bypass regressions
#   stress      — Extended (~5min): integration + ignored stress scenarios
#                 for race conditions and resource leaks

# Tier 1: Windows sandbox smoke tests (fast: launch, hooks, basic isolation)
# Covers: Job Objects, DLL injection, FS path rewriting, basic net/proc hooks
test-windows-sandbox-smoke:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo test -p ah-sandbox-interpose-shim -p ah-sandbox-supervisor-proto -p ah-sandbox-windows -p ah-sandbox-windows-e2e-tests --test smoke_tests

# Tier 2: Windows sandbox integration tests (comprehensive: all milestones)
# Covers: smoke + approval, network, resource, cache, token, residue, regression tests
test-windows-sandbox-integration:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo test -p ah-sandbox-interpose-shim -p ah-sandbox-supervisor-proto -p ah-sandbox-windows -p ah-sandbox-windows-e2e-tests

# Tier 3: Windows sandbox stress tests (extended: repeated launch/teardown)
# Covers: integration + stress scenarios for race conditions and resource leaks
test-windows-sandbox-stress:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo test -p ah-sandbox-interpose-shim -p ah-sandbox-supervisor-proto -p ah-sandbox-windows -p ah-sandbox-windows-e2e-tests -- --include-ignored

test-cloud-automation-playwright-mock:
    cd electron-app && yarn tsc -p ../tests/tools/mock-cloud-agent-service/tsconfig.json
    cd electron-app && node ../tests/tools/mock-cloud-agent-service/dist/playwright-mock.js

# Credential-Automation M0: the hermetic mock-provider Playwright harness.
# Builds the ah-cred-test-server binary, then drives REAL Chromium through the
# navigate -> submit -> token pipeline against it (no WebUI servers, no network).
# Runs under Xvfb for the same browser stability the other e2e targets rely on.
test-cred-mock-e2e:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -p ah-cred-test-server --bin ah-cred-test-server
    target_dir="${CARGO_TARGET_DIR:-{{root-dir}}/target}"
    bin="$target_dir/debug/ah-cred-test-server"
    cd "{{root-dir}}/webui/e2e-tests"
    AH_CRED_TEST_SERVER_BIN="$bin" \
        "{{root-dir}}/scripts/xvfb-run-test.sh" \
        node ../../node_modules/playwright/cli.js test --config=cred-harness/playwright.config.ts

# Credential-Automation M3: the AH-managed login-passkey ceremony under real
# Chromium. Builds the ah-cred-test-server binary, then drives a CDP virtual
# authenticator through the provider's WebAuthn login against the mock RP (no
# WebUI servers, no network). Runs under Xvfb like the other browser e2e targets.
test-cred-passkey-e2e:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -p ah-cred-test-server --bin ah-cred-test-server
    target_dir="${CARGO_TARGET_DIR:-{{root-dir}}/target}"
    bin="$target_dir/debug/ah-cred-test-server"
    cd "{{root-dir}}/webui/e2e-tests"
    AH_CRED_TEST_SERVER_BIN="$bin" \
        "{{root-dir}}/scripts/xvfb-run-test.sh" \
        node ../../node_modules/playwright/cli.js test --config=cred-harness/playwright.config.ts \
        e2e_ah_managed_login_passkey_unattended_login

# TPWI M22 (closing M21 residual 3): the Mode B bridge round trip in a REAL
# browser — agent MCP client -> relay -> embed iframe -> in-page MCP server and
# back — with the result asserted from the IN-PAGE HANDLER'S OWN RECORD rather
# than from the client. The client already believes it got an answer (M21 proves
# that over a real socket); moving the assertion to the far end is the only
# thing a browser buys.
#
# No WebUI servers and no platform binary: the spec starts its own HTTP +
# RFC 6455 relay in-process. Runs under Xvfb like the other browser e2e targets.
test-tpwi-m22-browser-e2e:
    #!/usr/bin/env bash
    set -euo pipefail
    cd "{{root-dir}}/webui/e2e-tests"
    "{{root-dir}}/scripts/xvfb-run-test.sh" \
        node ../../node_modules/playwright/cli.js test --config=tpwi-m22/playwright.config.ts

# Self-Hosted-Fleet M14: the local WebUI's fleet launch
# (test_workstation_launches_on_chosen_fleet_executor) and the OSS guard on
# hosted-only routes (test_oss_hides_hosted_routes), in a real browser against
# real `ah` binaries — an `ah server start` hub, `ah server enrollment-agent`
# executors and a workstation `ah daemon serve` serving the CSR WebUI build
# (shf-m14/fleet-harness.ts). No mock server and no dev server. Builds the
# `ah` binary, the WebUI libraries and the CSR WebUI first, so the run never
# exercises stale artifacts. Runs under Xvfb like the other browser e2e targets.
[positional-arguments]
test-shf-m14-webui-e2e *args: webui-build-libs webui-build-csr
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -p ah-cli --bin ah
    target_dir="${CARGO_TARGET_DIR:-{{root-dir}}/target}"
    cd "{{root-dir}}/webui/e2e-tests"
    AH_BIN="$target_dir/debug/ah" \
        AH_WEBUI_DIR="{{root-dir}}/webui/app/dist/client" \
        "{{root-dir}}/scripts/xvfb-run-test.sh" \
        node ../../node_modules/playwright/cli.js test --config=shf-m14/playwright.config.ts "$@"

# Self-Hosted-Fleet M15 browser tests: fleet sessions in the local WebUI —
# the merged session list with origin badges, and the terminal panel driving
# a session on a hub's enrolled executor through the workstation daemon
# (interactive and watch-only). The same real processes as M14
# (shf-m14/fleet-harness.ts); builds the `ah` binary, the WebUI libraries and
# the CSR WebUI first. Runs under Xvfb like the other browser e2e targets.
[positional-arguments]
test-shf-m15-webui-e2e *args: webui-build-libs webui-build-csr
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -p ah-cli --bin ah
    target_dir="${CARGO_TARGET_DIR:-{{root-dir}}/target}"
    cd "{{root-dir}}/webui/e2e-tests"
    AH_BIN="$target_dir/debug/ah" \
        AH_WEBUI_DIR="{{root-dir}}/webui/app/dist/client" \
        "{{root-dir}}/scripts/xvfb-run-test.sh" \
        node ../../node_modules/playwright/cli.js test --config=shf-m15/playwright.config.ts "$@"

# The WebUI terminal bridge against a real session (specs/WebUI-PRD.md,
# "Terminal bridge decisions"): a real workstation daemon with an isolated
# AH_HOME launches a real session, and headless Chromium checks that the task
# page opens on its native terminal, paints a screen drawn before the in-memory
# backlog's horizon, and that typed keys, application-cursor arrows and a
# bracketed paste reach the session. Also the hub's own WebUI
# (agent-harbor#664): a browser signs in to a real hub with its password, finds
# a session placed on a real enrolled executor and types into its terminal, and
# an address that names no page shows "Page not found". Builds the `ah` binary,
# the WebUI libraries and the CSR WebUI first; runs under Xvfb like the other
# browser e2e targets.
[positional-arguments]
test-webui-term-e2e *args: webui-build-libs webui-build-csr
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -p ah-cli --bin ah
    target_dir="${CARGO_TARGET_DIR:-{{root-dir}}/target}"
    cd "{{root-dir}}/webui/e2e-tests"
    AH_BIN="$target_dir/debug/ah" \
        AH_WEBUI_DIR="{{root-dir}}/webui/app/dist/client" \
        "{{root-dir}}/scripts/xvfb-run-test.sh" \
        node ../../node_modules/playwright/cli.js test --config=webui-term/playwright.config.ts "$@"

# The WebUI's calls against a real hub and a real call engine
# (webui/e2e-tests/voice-calls; VCP-M1d's vcp_1d_call_survives_navigation): the
# voice prototypes' conductor as the engine on its local stubs, an `ah server
# start` hub pointed at it, and a browser that answers a call and keeps it
# across pages. Needs the conductor's Python environment
# (PoC/voice-mode/conductor/run.sh once, or AH_VOICE_CONDUCTOR_PYTHON). The
# browser's microphone is Chromium's fake device and its audio is muted.
[positional-arguments]
test-voice-calls-e2e *args: webui-build-libs webui-build-csr
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -p ah-cli --bin ah
    target_dir="${CARGO_TARGET_DIR:-{{root-dir}}/target}"
    cd "{{root-dir}}/webui/e2e-tests"
    AH_BIN="$target_dir/debug/ah" \
        AH_WEBUI_DIR="{{root-dir}}/webui/app/dist/client" \
        "{{root-dir}}/scripts/xvfb-run-test.sh" \
        node ../../node_modules/playwright/cli.js test --config=voice-calls/playwright.config.ts "$@"

# The phone PWA's fast loop on a real phone (scripts/phone-dev-loop.sh): a dev
# hub on this host serving the CSR build from disk, reached by a USB phone on
# another host through one ssh session and `adb reverse`; Playwright drives
# Chrome on the phone through the forwarded adb server. No gates: they apply
# when the work lands. Examples: `just phone-dev up --phone-host m4`,
# `just phone-dev status`, `just phone-dev down`.
[positional-arguments]
phone-dev *args:
    "{{root-dir}}/scripts/phone-dev-loop.sh" "$@"

# The phone PWA against a real hub (specs/Phone-PWA.md; plan
# milestones/2026-11-27-Agent-Harbor-Phone.milestones.org): each spec starts an
# `ah server start` hub of its own serving the CSR build, and drives it from an
# emulated Pixel 7 (Chromium) and iPhone 13 (WebKit): the manifest and icons,
# the service worker's registration, its offline shell and its never-cached
# API, and the microphone policy. Builds the `ah` binary, the WebUI libraries
# and the CSR WebUI first; runs under Xvfb like the other browser e2e targets.
[positional-arguments]
test-phone-pwa-e2e *args: webui-build-libs webui-build-csr
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -p ah-cli --bin ah
    target_dir="${CARGO_TARGET_DIR:-{{root-dir}}/target}"
    cd "{{root-dir}}/webui/e2e-tests"
    AH_BIN="$target_dir/debug/ah" \
        AH_WEBUI_DIR="{{root-dir}}/webui/app/dist/client" \
        "{{root-dir}}/scripts/xvfb-run-test.sh" \
        node ../../node_modules/playwright/cli.js test --config=phone-pwa/playwright.config.ts "$@"

# Tests of the phone dev loop script (its hub lifecycle and exact commands).
test-phone-dev-loop:
    cd "{{root-dir}}" && python3 -m unittest tests/phone_dev_loop_test.py

# M12c (WPAR-AREQ3, WPAR-AREQ4) against a real hub: the WebUI's account switch
# in a real browser, with the in-process hub, the real remote LLM proxy with two
# enrolled accounts, the replay provider and the WebUI sidecar that the Rust
# launcher starts (crates/ah-cli/tests/remote_llm_proxy_e2e.rs,
# webui_account_switch_real_hub). The launcher runs the browser child
# (webui/e2e-tests/tests/status-row-parity-account-switch.real-hub.spec.ts) and
# asserts on the credentials the replay provider saw; it stops every process it
# started. Builds the proxy and its probe agent first.
webui-account-switch-real-hub:
    cargo build --locked -p llm-api-proxy --bins
    "{{ root-dir }}/scripts/run-test-suite.sh" cargo nextest run --locked --profile single -p ah-cli --test remote_llm_proxy_e2e webui_account_switch_real_hub --run-ignored only

# Run mock chat interface tests (M0.2 - standalone, no Electron required)
# Uses headless Chromium via Playwright to test the /chat endpoint
test-cloud-automation-chat-mock:
    cd electron-app && yarn tsc -p ../tests/tools/mock-cloud-agent-service/tsconfig.json
    ./scripts/xvfb-run-test.sh node tests/tools/mock-cloud-agent-service/dist/chat-test.js

# The live real-site suite (BRW-AREQ1, milestone AQ6): read-only flows against
# the sites of the operator's own suite file (browser-real-sites.toml in the
# user configuration, never in this repository), each site reported pass,
# challenge or block. Opt-in and NEVER part of CI: it refuses to run when CI is
# set, and no CI recipe or workflow may call it (the browser_real_sites test
# checks). Needs the Electron automation host built
# (`yarn workspace agent-harbor-gui run build:dev`).
# See specs/Browser-Automation/Browser-Command.md § The real-site suite.
[doc("Run the live real-site suite over the operator's site list (never in CI)")]
[positional-arguments]
browser-real-sites *args:
    if [ -n "${CI:-}" ]; then echo "browser-real-sites: refusing to run with CI set; the real-site suite never runs in CI" >&2; exit 1; fi
    if [ ! -f "{{root-dir}}/electron-app/dist-electron/index.js" ]; then echo "browser-real-sites: build the Electron automation host first: yarn workspace agent-harbor-gui run build:dev" >&2; exit 1; fi
    cargo run -q -p ah-cli --bin ah -- browser real-sites "$@"

# Run live test framework tests (M-Live-0)
# Tests the infrastructure for live integration testing against real third-party websites.
# Requires authenticated browser profile at ~/.local/share/agent-browser-profiles/default/
# Skips gracefully if profile doesn't exist or SKIP_LIVE_TESTS=true is set.
# See milestones/2026-11-19-Cloud-Sessions.milestones.org for details.
test-live-framework:
    cd electron-app && yarn test --project=unit --grep "Live Test Framework"

# Run live ChatGPT tests (M-Live-ChatGPT)
# Validates ChatGPT adapter against chatgpt.com with authenticated profile.
# Requires: M-Live-0 passing, authenticated ChatGPT session in profile.
test-live-chatgpt:
    cd electron-app && yarn test --project=unit --grep "M-Live-ChatGPT"

# Run live Claude tests (M-Live-Claude)
# Validates Claude adapter against claude.ai with authenticated profile.
test-live-claude:
    cd electron-app && yarn test --project=unit --grep "M-Live-Claude"

# Run live Gemini tests (M-Live-Gemini)
# Validates Gemini adapter against gemini.google.com with authenticated profile.
test-live-gemini:
    cd electron-app && yarn test --project=unit --grep "M-Live-Gemini"

# Run live Grok tests (M-Live-Grok)
# Validates Grok adapter against grok.com with authenticated profile.
test-live-grok:
    cd electron-app && yarn test --project=unit --grep "M-Live-Grok"

# Run all live tests (framework + all services)
# Runs the complete live integration test suite against real websites.
# WARNING: This makes real requests to third-party services and may trigger rate limits.
test-live-all:
    just test-live-framework
    just test-live-chatgpt
    just test-live-claude
    just test-live-gemini
    just test-live-grok

# Live Test Display Modes
# =======================
# These targets run live tests in different display configurations.
# Use these instead of test-live-all when you want to control visibility.
#
# Nested compositor visibility strategies:
#   1. Invisible (--): headless compositor, no window at all, tests run silently
#   2. Visible via window (--window): compositor shows as a window on your desktop
#   3. Visible via stream (--stream): headless compositor, mpv shows real-time video

# Run all live tests in headless mode (no browser window)
# Useful for CI or when you don't want browser windows popping up.
# Note: Some services may have stricter bot detection in headless mode.
test-live-headless:
    LIVE_TESTS_MODE=headless just test-live-all

# Run all live tests in read-only mode (no prompt submission)
# Only tests login detection, UI inspection, and navigation - no mutations.
# Useful for initial validation without modifying service state.
test-live-readonly:
    LIVE_TESTS_READONLY=true just test-live-all

# Run all live tests in headless + read-only mode
# The safest option - no windows, no mutations.
test-live-headless-readonly:
    LIVE_TESTS_MODE=headless LIVE_TESTS_READONLY=true just test-live-all

# Run all live tests in a nested Wayland compositor (invisible - no window)
# Browser runs inside a headless Wayland session - no windows on your desktop.
# Tests run silently in the background.
test-live-nested:
    LIVE_TESTS_MODE=nested ./scripts/wayland-run-test.sh just test-live-all

# Run all live tests with the compositor as a visible window
# The Sway compositor appears as a window on your desktop where you can
# watch the browser automation in real-time.
test-live-nested-window:
    LIVE_TESTS_MODE=nested ./scripts/wayland-run-test.sh --window just test-live-all

# Run all live tests with real-time video streaming to mpv
# Headless compositor but video is streamed to mpv player for live viewing.
# Alternative visibility strategy - useful when compositor window is inconvenient.
test-live-nested-stream:
    LIVE_TESTS_MODE=nested ./scripts/wayland-run-test.sh --stream just test-live-all

# Run all live tests in nested compositor with video recording (invisible)
# Records the entire test session to target/test-recordings/ for later review.
test-live-nested-record:
    LIVE_TESTS_MODE=nested ./scripts/wayland-run-test.sh --record just test-live-all

# Run all live tests with compositor window + video recording
# Watch live AND save a recording for later review.
test-live-nested-window-record:
    LIVE_TESTS_MODE=nested ./scripts/wayland-run-test.sh --window --record just test-live-all

# Run all live tests in a nested X11 display (Xvfb) - invisible
# Alternative to Wayland for systems where Wayland isn't available.
test-live-xvfb:
    LIVE_TESTS_MODE=nested ./scripts/xvfb-run-test.sh just test-live-all

# Run all live tests in Xvfb with video recording (invisible)
test-live-xvfb-record:
    LIVE_TESTS_MODE=nested ./scripts/xvfb-run-test.sh --record just test-live-all

# Run all live tests in Xvfb with live video streaming to mpv
test-live-xvfb-stream:
    LIVE_TESTS_MODE=nested ./scripts/xvfb-run-test.sh --stream just test-live-all

# Persistent Compositor for Development
# =====================================
# These targets manage a long-running compositor for iterative test development.
# Start the compositor once, then run tests multiple times without restarting.
# Each git worktree gets its own isolated compositor instance.

# Start a persistent compositor (headless - invisible)
# The compositor stays running in background. Tests auto-detect it.
test-live-compositor-start:
    ./scripts/live-test-compositor.sh start
    @echo ""
    @echo "To use in this shell, run:"
    @echo '    eval "$(./scripts/live-test-compositor.sh env)"'

# Start a persistent compositor (windowed - visible on desktop)
# The Sway compositor appears as a window where you can watch browser automation.
test-live-compositor-start-window:
    ./scripts/live-test-compositor.sh start --window
    @echo ""
    @echo "To use in this shell, run:"
    @echo '    eval "$(./scripts/live-test-compositor.sh env)"'

# Stop the persistent compositor
test-live-compositor-stop:
    ./scripts/live-test-compositor.sh stop

# Check compositor status
test-live-compositor-status:
    ./scripts/live-test-compositor.sh status

# Start video recording (compositor must be running)
# Recording continues until you run test-live-compositor-record-stop
test-live-compositor-record-start:
    ./scripts/live-test-compositor.sh record start

# Stop video recording
test-live-compositor-record-stop:
    ./scripts/live-test-compositor.sh record stop

# Run live tests with automatic compositor detection
# If a persistent compositor is running, tests use it automatically.
# Otherwise, tests run with their default display mode.
test-live-dev:
    @if ./scripts/live-test-compositor.sh status 2>/dev/null | grep "Running" > /dev/null; then \
        echo "Using persistent compositor..."; \
        eval "$(./scripts/live-test-compositor.sh env)" && just test-live-all; \
    else \
        echo "No persistent compositor found. Starting one-shot nested session..."; \
        just test-live-nested; \
    fi

# Run a single service test with automatic compositor detection
# Usage: just test-live-dev-service claude
test-live-dev-service service:
    @if ./scripts/live-test-compositor.sh status 2>/dev/null | grep "Running" > /dev/null; then \
        echo "Using persistent compositor..."; \
        eval "$(./scripts/live-test-compositor.sh env)" && just test-live-{{service}}; \
    else \
        echo "No persistent compositor. Run: just test-live-compositor-start"; \
        exit 1; \
    fi

# Build mock TUI dashboard binary
build-mock-tui-dashboard:
    cd tests/tools/mock-tui-dashboard && cargo build --bin mock-tui-dashboard

# Launch an isolated debug dashboard for manual testing.
# Safe to run alongside the release daily-driver dashboard.
dev-dashboard:
    ./scripts/dev-dashboard.sh

# Run mock TUI dashboard (new MVVM architecture)
run-mock-tui-dashboard: build-mock-tui-dashboard
    cd tests/tools/mock-tui-dashboard && cargo run --bin mock-tui-dashboard

# Build session browser TUI
build-session-browser:
    cd tests/tools/session-browser && cargo build --bin session-browser

# Run session browser TUI (for discovering and viewing coding agent sessions)
run-session-browser: build-session-browser
    cd tests/tools/session-browser && cargo run --bin session-browser

# Snapshot Testing with Insta
# ===========================

# Accept all pending snapshot changes (use when snapshots have legitimately changed)
# This is the most common command when developing - it accepts the current test output
# as the new expected snapshots. Always review changes first with 'just insta-review'
# to ensure the changes are correct and not regressions.
insta-accept:
    cargo insta accept

# Interactively review snapshot changes before accepting them
# This opens a terminal UI where you can see diffs between old and new snapshots,
# and choose which ones to accept, reject, or skip. Use this instead of blindly
# accepting all changes to avoid missing regressions.
insta-review:
    cargo insta review

# Reject all pending snapshot changes (reverts to previous snapshots)
# Useful when you've made changes that shouldn't affect snapshots, or when
# you want to undo accidental snapshot updates.
insta-reject:
    cargo insta reject

# Run tests and check snapshots without updating them
# This verifies that current snapshots match expected state. Use this in CI
# or when you want to ensure no unexpected snapshot changes occurred.
insta-test:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo insta test

# Show all pending snapshots that need to be reviewed
# Useful for getting an overview of what snapshots have changed without
# opening the interactive review interface.
insta-pending:
    cargo insta pending-snapshots

# Run snapshot tests for specific packages (useful for focused testing)
# Example: just insta-test-pkg ah-mux
insta-test-pkg pkg:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo insta test -p {{pkg}}

# Accept snapshots for specific packages (useful when only one package changed)
# Example: just insta-accept-pkg ah-mux
insta-accept-pkg pkg:
    cargo insta accept -p {{pkg}}

# Quick workflow: test snapshots, show status
# This runs snapshot tests and reports whether snapshots are up to date or need review
# Note: Some snapshots (like tmux golden snapshots) capture dynamic terminal output
# and may need periodic acceptance due to timing/environment differences.
insta-check:
    "{{root-dir}}/scripts/run-test-suite.sh" ./scripts/insta-test.sh

# The commercial platform workspace gets its own clippy pass: this workspace
# COMPILES its crates as path dependencies but `cargo clippy --workspace` only
# lints workspace members, so platform code was previously never linted from
# here (and platform/AGENTS.md tells contributors to run clippy from the parent).

# Both lint and format gates first prove that cargo dispatches to the pinned
# toolchain's clippy and rustfmt (scripts/check-cargo-subcommand-toolchain.sh):
# cargo searches CARGO_HOME/bin before PATH for subcommands, and a rustup
# install there once made these recipes run a newer clippy than the pinned one.

# Lint Rust code (both workspaces)
lint-rust:
    #!/usr/bin/env bash
    set -uo pipefail
    "{{root-dir}}/scripts/check-cargo-subcommand-toolchain.sh" clippy || exit 1
    status=0
    cargo clippy --locked {{RUST_TEST_SELECTOR_PLATFORM}} {{RUST_TEST_EXCLUDES_PLATFORM}} || status=$?
    if [ -f "{{commercial-manifest}}" ]; then
      cargo clippy --locked --manifest-path "{{commercial-manifest}}" --workspace || status=$?
    fi
    exit $status

# Scan a cloud-VM base image root (or OCI layer tarball) for baked-in
# credentials. The Packer post-processor in ah-vm-image-templates calls this
# tool against the mounted produced image. The image-templates repo wires its
# own CI; this recipe exists so workspace contributors can dry-run the guard
# locally and so CI smoke fixtures can hit it without bespoke scripting.
#
# Usage:
#   just lint-image <mounted-root>
#   just lint-image --oci-layer <layer.tar(.gz)>
lint-image *ARGS:
    cargo run --quiet -p ah-image-credential-guard --bin ah-image-credential-guard -- scan {{ARGS}}

# Format Rust code
fmt-rust:
    # The - prefix below means that errors from this command are ignored
    - {{PRECOMMIT_CMD}} {{PRECOMMIT_CONFIG}} run rustfmt --all-files

# `--all` means "all members of THIS workspace", so the platform submodule needs
# its own invocation.
#
# On Windows `cargo fmt --all` cannot run at all: it builds ONE rustfmt command
# line carrying every source path in the workspace, and with ~200 members and
# `D:\ah\dev\agent-harbor\crates\…` paths that exceeds CreateProcess's 32767
# character limit. The failure is `The filename or extension is too long.
# (os error 206)` followed by cargo fmt's usage text, which reads like a bad
# flag rather than a length limit and has cost several contributors time.
#
# There is no rustfmt or cargo flag that batches, so the fix is to invoke it per
# package, which keeps each command line short. Windows only: on Linux and macOS
# (which is what CI runs) `--all` is one process instead of ~200 and there is no
# limit to hit, so the gate CI depends on is unchanged.

# Check Rust code formatting, both workspaces (used by CI)
fmt-rust-check:
    #!/usr/bin/env bash
    set -uo pipefail
    "{{root-dir}}/scripts/check-cargo-subcommand-toolchain.sh" fmt || exit 1
    status=0

    # Format-check one workspace, batching per package where the host requires
    # it. $1 is an optional --manifest-path argument pair.
    fmt_workspace() {
      case "$(uname -s)" in
        MINGW*|MSYS*|CYGWIN*)
          local names
          # `workspace_members`, not every entry in `packages`: metadata also
          # lists local path dependencies that live in the OTHER workspace, and
          # `cargo fmt -p` rejects those with "is not a member of the
          # workspace". They are covered by their own workspace's pass.
          # `tr -d '\r'`: python3 on Windows writes stdout in text mode, so each
          # name arrives with a trailing CR and cargo reports every package as
          # "not a member of the workspace".
          names="$(cargo metadata --no-deps --format-version 1 "$@" | python3 -c 'import json,sys; d=json.load(sys.stdin); m=set(d["workspace_members"]); print("\n".join(p["name"] for p in d["packages"] if p["id"] in m))' | tr -d '\r')" || return 1
          local result=0
          while IFS= read -r name; do
            [ -n "$name" ] || continue
            cargo fmt "$@" -p "$name" --check || result=$?
          done <<< "$names"
          return $result
          ;;
        *)
          cargo fmt "$@" --all --check
          ;;
      esac
    }

    fmt_workspace || status=$?
    if [ -f "{{commercial-manifest}}" ]; then
      fmt_workspace --manifest-path "{{commercial-manifest}}" || status=$?
    fi
    exit $status

# Build release binary for sbx-helper
build-sbx-helper-release:
    cargo build --release -p sbx-helper

legacy-test:
    export RUBYLIB=legacy/ruby/lib && ruby -Ilegacy/ruby/test legacy/ruby/test/run_tests_shell.rb

# Run only snapshot-related tests (ZFS, Btrfs, and Git providers)
legacy-test-snapshot:
    RUBYLIB=legacy/ruby/lib ruby scripts/run_snapshot_tests.rb

# Lint the Ruby codebase
legacy-lint:
    rubocop legacy/ruby

# Auto-fix lint issues where possible
legacy-lint-fix:
    rubocop --autocorrect-all legacy/ruby

# Build and publish the gem
legacy-publish-gem:
    gem build legacy/ruby/agent-task.gemspec && gem push agent-task-*.gem

# Validate all JSON Schemas with ajv (meta-schema compile)
conf-schema-validate:
    scripts/conf-schema-validate.sh

# `specs/config.schema.expected.json` is a GENERATED artifact that is checked in
# on purpose: it is the reviewable record of the `ah` configuration surface, and
# a schema change should show up as a diff in a pull request.
#
# `crates/config-core/build.rs` renders it from the `SchemaRoot` mirror it
# carries and VERIFIES the checked-in copy on every build. A mismatch fails the
# build and names this recipe; the build script deliberately does NOT rewrite the
# file on its own, because a build script that edits a tracked file turns every
# cargo-invoking pre-commit hook into a source of "files were modified by this
# hook" — a worktree mutation the developer never asked for and cannot attribute.
#
# Run this after changing the configuration surface, then review and commit the
# resulting diff. Equivalent to `AH_UPDATE_GENERATED=1 cargo build -p config-core`;
# `AH_UPDATE_GENERATED` is the same opt-in `ah-domain-types` uses for its
# generated TypeScript view.

# Regenerate the checked-in config JSON Schema (specs/config.schema.expected.json)
regen-config-schema:
    AH_UPDATE_GENERATED=1 cargo build --locked -p config-core
    @git --no-pager diff --stat -- specs/config.schema.expected.json

# Check TOML files with Taplo (uses schema mapping if configured)
conf-schema-taplo-check:
    ./scripts/lint-toml.sh

# Serve schema docs locally with Docson (opens http://localhost:3000)
conf-schema-docs:
    docson -d specs/schemas

# Validate Mermaid diagrams in Markdown with mermaid-cli (mmdc)
md-mermaid-check:
    bash scripts/md-mermaid-validate.sh

# Lint Markdown structure/style in specs with markdownlint-cli2
md-lint:
    markdownlint-cli2 "specs/**/*.md"

# Check external links in Markdown with lychee. `specs/Public` is a symlink
# to `specs/` itself, so the glob would walk it about 40 levels deep (until
# ELOOP) and check every document again at each level; skip it.
md-links:
    lychee --config .lychee.toml --accept "200..=299,403" --no-progress --require-https --max-concurrency 8 --exclude-path 'specs/Public/' "specs/**/*.md"

# Seed the lychee cache with known-good URLs (run once after cloning)
# This adds manually verified URLs that may fail automated checks (bot detection, etc.)
lychee-seed-cache:
    ./scripts/lychee-seed-cache.sh

# Clean lychee cache of failed entries (network errors get cached with empty status)
lychee-clean-cache:
    ./scripts/lychee-clean-cache.sh

# Add URLs to the known-good list (for URLs that fail automated checks)
allow-urls *urls:
    ./scripts/lychee-allow-urls.sh {{urls}}

# lint-specs' checks (markdownlint, cspell, lychee) on the given spec paths
# only, every one fatal; for a plan that verifies its own specs.
lint-spec-paths +paths:
    scripts/lint-spec-paths.sh {{paths}}

# Spell-check Markdown with cspell (uses default dictionaries unless configured)
md-spell:
    cspell "specs/**/*.md"

# Add words to the shared cspell allow-list
allow-words *words:
    ./scripts/allow_words.py {{words}}
    @git add .cspell.json

# Sync spell-check dictionaries (cspell + vale) without adding new words
sync-spell-dicts:
    python3 scripts/allow_words.py --sync

# Test that spell checking tools (cspell and vale) work correctly
test-spell-checking:
    ./scripts/test_spell_checking.py

# Check that the test environment is properly configured
# This consolidates all prerequisite checks for running the test suite
# Use --ci flag in CI pipelines to fail on critical errors
check-test-environment *args:
    scripts/check-test-environment.sh {{args}}

# Create reusable file-backed filesystems for testing ZFS and Btrfs providers
# This sets up persistent test environments in ~/.cache/agent-harbor
create-test-filesystems:
    scripts/create-test-filesystems.sh

# Check the status of test filesystems
check-test-filesystems:
    scripts/check-test-filesystems.sh

# Clean up test filesystems created by create-test-filesystems
cleanup-test-filesystems:
    scripts/cleanup-test-filesystems.sh

# Detach leaked agentharborfs-fskit disk-image attachments (macOS). These accumulate
# when FSKit test processes are killed before teardown and eventually wedge
# macOS fskitd (see scripts/cleanup-leaked-fskit-attachments.sh). Safe to run
# any time; run it after a reboot to reclaim wedged attachments.
cleanup-leaked-fskit-attachments:
    scripts/cleanup-leaked-fskit-attachments.sh

# Reboot-free reset of a wedged macOS FSKit stack: clears phantom livefsd mount
# registrations (LiveFS error 516) and fskitd descriptor exhaustion via
# `sudo killall fskitd`. Self-gates: acts only when it confirms the problem and
# no live AgentHarborFS mount is present. Use `--check` to just report status.
reset-fskitd *ARGS:
    scripts/reset-fskitd.sh {{ARGS}}

# Launch the AH filesystem snapshots daemon for testing (requires sudo)
legacy-start-ah-fs-snapshots-daemon:
    legacy/scripts/launch-ah-fs-snapshots-daemon.sh

# Stop the AH filesystem snapshots daemon
legacy-stop-ah-fs-snapshots-daemon:
    legacy/scripts/stop-ah-fs-snapshots-daemon.sh

# Check status of AH filesystem snapshots daemon
legacy-check-ah-fs-snapshots-daemon:
    ruby legacy/scripts/check-ah-fs-snapshots-daemon.rb

# Build ah-fs-snapshots-daemon binary
build-daemon:
    cargo build --package ah-fs-snapshots-daemon

# Build all binaries needed for daemon integration tests
build-daemon-tests: build-daemon

# Launch the new Rust AH filesystem snapshots daemon for testing (requires sudo)
start-ah-fs-snapshots-daemon:
    scripts/start-ah-fs-snapshots-daemon.sh

# Stop the new Rust AH filesystem snapshots daemon
stop-ah-fs-snapshots-daemon:
    scripts/stop-ah-fs-snapshots-daemon.sh

# Restart the new Rust AH filesystem snapshots daemon
restart-ah-fs-snapshots-daemon:
    scripts/restart-ah-fs-snapshots-daemon.sh

# Check status of the new Rust AH filesystem snapshots daemon
check-ah-fs-snapshots-daemon:
    scripts/check-ah-fs-snapshots-daemon.sh

clean-restart-ah-fs-snapshots-daemon:
    just stop-ah-fs-snapshots-daemon
    just cleanup-test-filesystems
    # Sweep only THIS worktree's leftovers, and only processes a recorded
    # launch started. This used to be two `sudo killall` calls, which match by
    # binary name and so killed every sibling worktree's daemon too -- the
    # daemon is per worktree, not per host. The sweep exits 1 when a daemon no
    # record accounts for is still running, which stops the clean restart
    # before it recreates the filesystems under it.
    ./scripts/kill-worktree-ah-fs-snapshots-daemons.sh
    just create-test-filesystems
    just start-ah-fs-snapshots-daemon

# Contract test: the daemon start/stop/sweep scripts stop only the daemon they
# recorded (PID + start time), never one found by name or pattern. Uses
# stand-in processes; needs no sudo and touches no running daemon.
test-ah-fs-snapshots-daemon-records:
    ./scripts/test-ah-fs-snapshots-daemon-records.sh

# ===== Development Workflow Commands =====

# Setup passwordless sudo for daemon development (ONE-TIME, macOS only, requires your password)
setup-daemon-dev-sudo:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "$(uname -s)" != "Darwin" ]; then
        echo "Error: Daemon dev sudo setup is macOS-only"
        exit 1
    fi
    ./scripts/dev/setup-daemon-dev-sudo.sh

# Restart daemon with debug build (stop, rebuild, start + mount)
restart-daemon-dev:
    just stop-ah-fs-snapshots-daemon
    scripts/start-ah-fs-snapshots-daemon.sh --debug

# Restart daemon with debug build, skip mount (useful for quick iteration)
restart-daemon-dev-no-mount:
    just stop-ah-fs-snapshots-daemon
    scripts/start-ah-fs-snapshots-daemon.sh --debug --skip-mount

# View daemon logs (development workflow)
logs-daemon-dev:
    tail -f ~/Library/Logs/agent-harbor/ah-fs-snapshots-daemon.log

# Run comprehensive daemon integration tests (requires test filesystems)
test-daemon-integration: build-daemon-tests
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo test --package ah-fs-snapshots-daemon -- --nocapture integration

# Run filesystem snapshot provider integration tests (requires root for ZFS/Btrfs operations)
test-fs-snapshots: build-daemon-tests
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo test --package ah-fs-snapshots -- --nocapture integration

# Run filesystem snapshot provider unit tests only (no root required)
test-fs-snapshots-unit:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo test --package ah-fs-snapshots

# Verify that test-residue cleanup stays within the configured ZFS scope and
# never widens an exact destroy into a recursive operation.
test-zfs-cleanup-scope:
    scripts/tests/test-zfs-cleanup-scope.sh

# Verify that the native-tree cleanup reuses an empty, childless ZFS test tree
# instead of failing on a destroy another mount namespace keeps busy, and still
# destroys a tree holding data, a snapshot or an extra dataset.
test-zfs-cleanup-empty-tree:
    scripts/tests/test-zfs-cleanup-empty-tree.sh

# Verify that umount-fuse.sh stops only the FUSE host serving the mount point it
# was given, never every agentharborfs-fuse-host on the machine (Linux only).
test-umount-fuse-scope:
    scripts/tests/test-umount-fuse-scope.sh

# Verify that winfsp-rebaseall-kill-scope.ps1 (used by
# scripts/winfsp-rebaseall.bat) kills only a process whose own executable
# lives under the target Git-Bash root's usr\bin, never every bash.exe/
# mintty.exe/dash.exe/sh.exe/ssh-agent.exe/ssh-pageant.exe on the machine
# (Windows only; a no-op PASS elsewhere).
test-winfsp-rebaseall-kill-scope:
    bash scripts/tests/test-winfsp-rebaseall-kill-scope.sh

# Verify that winfsp-rebaseall.bat's consent gate actually refuses (kills
# nothing, never reaches dash/rebaseall) without confirmation, and that a
# confirmed `/y` run kills only the matched process and proceeds (Windows
# only; a no-op PASS elsewhere).
test-winfsp-rebaseall-consent-gate:
    bash scripts/tests/test-winfsp-rebaseall-consent-gate.sh

# Verify complete and inherited ZFS test delegation without mutating host ZFS.
test-zfs-test-delegation:
    @scripts/tests/test-zfs-test-delegation.sh

# Verify that create-test-filesystems.sh's ah_zfs falls back to sudo (or
# accepts a mount-only-by-root create) under errexit, using fake zfs and sudo.
test-zfs-privilege-fallback:
    @scripts/tests/test-zfs-privilege-fallback.sh

# Verify that start-ah-fs-snapshots-daemon.sh gives the root test daemon the
# fixed root PATH (root-owned system directories only), never the caller's
# dev-shell PATH with the checkout's dev-bin, using stand-ins for sudo,
# systemd-run and the daemon (Linux only; nothing is launched).
test-root-daemon-path:
    scripts/tests/test-root-daemon-path.sh

# Verify that start-ah-fs-snapshots-daemon.sh sets an earlier run's leftovers
# at the FUSE mount point aside without following symlinks planted under the
# set-aside names or at the mount point, and, run as root, as the developer
# (scripts/lib/stale-mount-point.sh; Linux only, in a temporary directory).
test-stale-mount-point:
    scripts/tests/test-stale-mount-point.sh

# Verify that cleanup-test-filesystems.sh's root removal of the shared
# $HOME/.cache/agent-harbor refuses a $HOME/.cache or cache directory that is,
# or becomes while sudo waits, a symlink (scripts/lib/remove-cache-dir.sh; in
# a temporary directory, with stand-ins for rm and sudo).
test-remove-cache-dir:
    scripts/tests/test-remove-cache-dir.sh

# Verify that the sudoers installers' root steps (scripts/lib/root-owned-install.sh)
# run no tool from the caller's PATH, and install, verify and remove the
# root-owned copies as documented (in a temporary directory, with planted tools
# and a sudo stand-in; the install cases need root and are skipped otherwise).
test-root-owned-install:
    scripts/tests/test-root-owned-install.sh

# Verify that the daemon start/stop scripts, run as root the way the
# agent-iteration sudoers drop-in runs their root-owned copies, never read,
# write or signal anything named by a path in the developer's directories:
# records live in root's state directory, developer-side steps run as the
# developer, and only the installed daemon binary's root process is signalled
# (in a temporary directory, with stand-ins for systemd-run, systemctl, sudo
# and the daemon; needs root and is skipped otherwise; Linux only).
test-root-daemon-records:
    scripts/tests/test-root-daemon-records.sh

# Verify that the test-suite wrapper hands Windows tests a PATH cmd.exe can
# still search: duplicates and missing entries dropped, order and lookups
# kept (scripts/lib/windows-search-path.sh). The identity elsewhere.
test-windows-search-path:
    scripts/tests/test-windows-search-path.sh

# Run all spec linting/validation in one go
lint-specs:
    scripts/lint-specs.sh

# Lint all milestone files (with test-name verification enabled)
lint-milestone-files:
    cargo run -q -p ah-cli --bin ah -- lint --check-tests milestones

# Multi-Version-Agent-Compatibility M6 coverage gate: assert every
# claude-code / codex version listed in DIY_{CLAUDE_CODE,CODEX}_VERSIONS
# (scripts/windows-devenv/toolchain-versions.env) and in the
# claude-code / codex attrs of nix/agent-versions.nix has a matching
# agent-requests/<tool>/<version>/tools.json.  See the M6 section of
# milestones/Multi-Version-Agent-Compatibility.milestones.org.
#
# Failing this gate means either:
#   (a) run `just record-agent-archive <tool> <version>` for each missing
#       version (preferred — the version is still in the rolling window), or
#   (b) drop the version from the plural lists in both files.
check-agent-archive-coverage:
    python3 "{{root-dir}}/scripts/check-agent-archive-coverage.py"

# Agent-Test-Matrix-Completion M2/M7: emit the AH_INSTALLED_<AGENT>_VERSIONS
# values CI exports before running the per-version session-file agreement
# matrices, for EVERY auto-tracked agent (claude-code, codex, goose, opencode,
# gemini, qwen, copilot). Realizes every in-window version of every agent from
# the `.#agentVersionMatrix` build — equivalently the individual
# `<slug>-versions.<ver>` outputs — and prints a `;`-joined list of per-version
# Nix store paths per agent as a shell `export` line. The interactive dev shell
# intentionally does NOT export these (agent binaries are tens/hundreds of MB
# each, ~150 versions across all agents), so CI runs
# `eval "$(just agent-matrix-env)"` to populate them on demand.
#
# Per-platform reality: github-release agents (goose/opencode/copilot) only
# expose versions whose CURRENT-platform asset is recorded in
# nix/agent-versions.nix, so the version keys come from each `<slug>-versions`
# attrset actually present on THIS platform (not the full declared list).
#
# COST: the first `nix build .#agentVersionMatrix` realizes every rolling-window
# agent binary for this platform (cache hits when the Cachix cache is warm; a
# cold run downloads/builds all of them — this is why it is a CI-only step, not
# a dev-shell export).
#
# Usage in CI:
#   eval "$(just agent-matrix-env)"
#   just test-rust-package acp-client-runs-scenario -E 'test(session_file_agreement_)'
agent-matrix-env:
    #!/usr/bin/env bash
    set -euo pipefail
    sys="$(nix eval --raw --impure --expr 'builtins.currentSystem')"
    prefix=".#legacyPackages.${sys}"
    # Realize the FULL per-version matrix once so every per-agent/version store
    # path resolved below is already built (subsequent per-version `nix build`
    # calls become cache hits). This is the heavy step.
    nix build --no-link "${prefix}.agentVersionMatrix"
    # env-var suffix -> the top-level `<slug>-versions` attrset whose keys are
    # the versions actually buildable on THIS platform.
    agents=(
        "CLAUDE_CODE:claude-code-versions"
        "CODEX:codex-versions"
        "GOOSE:goose-versions"
        "OPENCODE:opencode-versions"
        "GEMINI:gemini-versions"
        "QWEN:qwen-versions"
        "COPILOT:copilot-versions"
        "AMP:amp-versions"
        "CURSOR:cursor-versions"
        "GROK:grok-versions"
    )
    for entry in "${agents[@]}"; do
        suffix="${entry%%:*}"
        attr="${entry#*:}"
        mapfile -t vers < <(nix eval --json "${prefix}.${attr}" \
            --apply 'builtins.attrNames' \
            | python3 -c 'import json,sys; [print(v) for v in json.load(sys.stdin)]')
        paths=()
        for v in "${vers[@]}"; do
            p="$(nix build --no-link --print-out-paths \
                "${prefix}.${attr}.\"${v}\"")"
            paths+=("$p")
        done
        joined="$(IFS=';'; printf '%s' "${paths[*]}")"
        printf 'export AH_INSTALLED_%s_VERSIONS=%s\n' "${suffix}" "${joined}"
    done

# Build cgroup enforcement test binaries (fork_bomb, memory_hog, cpu_burner, test_orchestrator)
build-cgroup-test-binaries:
    cargo build {{CARGO_BUILD_CGROUP_ENFORCEMENT_TESTS}}

# Build overlay enforcement test binaries (overlay_test_orchestrator, blacklist_tester, overlay_writer)
build-overlay-test-binaries:
    cargo build {{CARGO_BUILD_OVERLAY_ENFORCEMENT_TESTS}}

# Build interpose shim test binaries (agentharborfs-e2e-test-helper).
#
# Uses CARGO_DEBUG_ENV — the same profile/incremental settings the
# `test-*` recipes use — because the tests that consume these artifacts
# (notably `just test-rust-package-focused ah-cli`) run under it. Without
# it, alternating between this recipe and a test recipe invalidates the
# whole dependency graph each way: the two disagree on
# CARGO_PROFILE_DEV_DEBUG / CARGO_INCREMENTAL, so every switch triggers a
# full rebuild of everything downstream of the shared dependencies. That
# is measurement hazard #1 in docs/AgentHarborFS-Overhead-Research-Log.md,
# and this is its fix rather than a note telling readers to work around it.
build-interpose-test-binaries:
    {{CARGO_DEBUG_ENV}} cargo build \
      {{CARGO_BUILD_AGENTHARBORFS_INTERPOSE_TEST}} \
      {{CARGO_BUILD_AGENTHARBORFS_DAEMON}} \
      {{CARGO_BUILD_AGENTHARBORFS_INTERPOSE_SHIM}}

# Build stackable-interpose e2e test binaries (test-program, call_real_demo) and shim libraries
build-stackable-interpose-test-binaries:
    cargo build \
      {{CARGO_BUILD_E2E_CALL_REAL_SHIM}} \
      {{CARGO_BUILD_E2E_SHIM_A}} \
      {{CARGO_BUILD_E2E_SHIM_B}} \
      {{CARGO_BUILD_E2E_STACKABLE_HOOKS_B}} \
      {{CARGO_BUILD_E2E_AUTO_PROPAGATION_SHIM}}
    cargo build {{CARGO_BUILD_E2E_STACKABLE_HOOKS}}

# Build command trace shim library needed for e2e tests
build-command-trace-shim:
    cargo build {{CARGO_BUILD_AH_COMMAND_TRACE_SHIM}}

build-fs-snapshots-harness:
    cargo build {{CARGO_BUILD_FS_SNAPSHOTS_HARNESS}}

# Build sbx-helper binary
build-sbx-helper:
    cargo build {{CARGO_BUILD_SBX_HELPER}}

# Build macOS sandbox launcher (ah-macos-launcher)
build-ah-macos-launcher:
    cargo build --bin ah-macos-launcher

# Local consumers build the CLI through the producer and ask for its output
# path. The dev shell may put Cargo artifacts outside this checkout.
build-cli-dev:
    {{CARGO_DEBUG_ENV}} cargo build --locked {{CARGO_BUILD_JOBS}} {{CARGO_BUILD_AH_CLI}} --bin ah

# Reprobuild's producer edge publishes the stable executable export. Cargo
# remains responsible for compiler freshness; do not skip it when output exists.
build-cli-repro: build-cli-dev
    @python3 -c 'import os, pathlib, shutil, tempfile; source = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "debug" / ("ah.exe" if os.name == "nt" else "ah"); dest = pathlib.Path("build/bin") / source.name; dest.parent.mkdir(parents=True, exist_ok=True); fd, name = tempfile.mkstemp(prefix=".ah-", dir=dest.parent); os.close(fd); temp = pathlib.Path(name); shutil.copy2(source, temp); temp.replace(dest)'

# Build the two PRODUCT binaries that the library-unit corpus resolves from the
# target directory. Deliberately NOT `build-rust-test-binaries`: that set exists
# for the integration suites and is exactly what `test-rust-unit-shard` declines
# to build. This is the minimal complement — one binary per real dependency:
#
#   * `ah` — `scripts/rust-test-binary-env.sh` unconditionally exports
#     `AH_CLI_BINARY=<target>/debug/ah`, so the variable is always PRESENT and a
#     test cannot tell "not provided" from "provided but never built". A unit
#     test that used it (`ah-cli`'s since-retired
#     `review::tests::remote_review_projects_only_selected_provenance_into_private_child_store`,
#     which copied the binary into a private review run) failed with a bare
#     `No such file or directory` — a missing artifact reading as a product bug.
#   * `agentharborfs-fuse-host` — `agentharborfs`'s
#     `modes::fuse::tests::test_find_fuse_host_binary` proves the host-discovery
#     path resolver returns a real file. Built WITHOUT `--features fuse` on
#     purpose: the feature is opt-in precisely because libfuse/macFUSE is absent
#     on many hosts (see that crate's Cargo.toml), and discovery is a path
#     contract, not a mount contract. The FUSE-capable build stays in
#     `build-fuse-test-binaries`, and both `RUST_TEST_EXCLUDES_LINUX` and
#     `RUST_TEST_EXCLUDES_MACOS` keep nextest from overwriting either one.
#
# `--bin` is a GLOBAL cargo target filter (see `build-mock-agent-acp-example`),
# so naming two binaries takes two invocations rather than one.
build-rust-unit-test-binaries:
    {{CARGO_DEBUG_ENV}} cargo build {{CARGO_BUILD_JOBS}} {{CARGO_BUILD_AH_CLI}} --bin ah
    # The unit shard runs tests that SPAWN these fixtures -- `ah-hang-diag`'s
    # own engine tests and `ah-command-trace-server`'s anti-halting monitor --
    # and they are in `CARGO_BUILD_RUST_TEST_BINARIES` (the full
    # `build-rust-test-binaries` set) but were missing here, so the shard
    # failed with "Fixture binary 'hang_stdin_block' not found ... (run `just
    # build-rust-test-binaries`)". Build just the fixtures rather than
    # depending on the whole set, which drags in FUSE and the snapshot
    # harness the unit shard does not need.
    {{CARGO_DEBUG_ENV}} cargo build {{CARGO_BUILD_JOBS}} {{CARGO_BUILD_HANG_DIAG_FIXTURES}}
    # Same shape, one crate over: `ah-cli` and `ah-agents` depend on
    # `ah-command-relay` as a LIBRARY, which produces no
    # `target/debug/ah-command-relay`, and the recorder looks for that binary
    # beside its own executable. Its live tests then fail with "the
    # ah-command-relay binary is not beside ...; build it (cargo build -p
    # ah-command-relay)" -- six of them on the darwin leg once M11 phase 2b
    # landed. It is in `CARGO_BUILD_RUST_TEST_BINARIES` already; the unit
    # shard needs it too.
    {{CARGO_DEBUG_ENV}} cargo build {{CARGO_BUILD_JOBS}} {{CARGO_BUILD_AH_COMMAND_RELAY}}
    {{ if os_family() == "windows" { "echo 'Skipping FUSE host build on Windows (test is linux/macos-gated)'" } else { CARGO_DEBUG_ENV + " cargo build " + CARGO_BUILD_JOBS + " -p agentharborfs-fuse-host --bin agentharborfs-fuse-host" } }}

# Build the real production CLI plus the bounded pressure/evidence binaries.
# The cgroup E2E must never substitute sbx-helper for `ah sandbox`.
build-cgroup-tests:
    cargo build {{CARGO_BUILD_AH_CLI}} --bin ah
    cargo build {{CARGO_BUILD_CGROUP_ENFORCEMENT_TESTS}} --bins

# Build all test binaries needed for overlay enforcement tests
build-overlay-tests: build-sbx-helper build-overlay-test-binaries

# Build network enforcement test binaries (network_test_orchestrator, connect_tester, port_collision_tester)
build-network-test-binaries:
    cargo build --bin network_test_orchestrator --bin connect_tester --bin port_collision_tester

# Build all test binaries needed for network enforcement tests
build-network-tests: build-sbx-helper build-network-test-binaries

# Build every binary the Linux sandbox isolation suites drive: sbx-helper, the
# debugging/overlay/network orchestrators and their probes, and `ah`.
# `{{CARGO_DEBUG_ENV}}` (`CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`), which
# this recipe and `test-sandbox-isolation` below were the only cargo
# invocations in the `Sandbox isolation` job to go without. Full debuginfo plus
# an incremental session is what fills a disk: run 40853255413 cleared its
# target root to 60 GiB free, passed the 20 GiB pre-flight, and then died
# compiling `ah-rest-server` with
#
#   error: failed to write file .../debug/incremental/ah_rest_server-.../
#   dep-graph.part.bin: No space left on device (os error 28)
#
# while `test-plugin-host-namespaces` and
# `test-delegated-session-native-sandbox`, in the same job, carried it.
build-sandbox-isolation-tests:
    {{CARGO_DEBUG_ENV}} cargo build -p sbx-helper -p debugging-enforcement -p overlay-enforcement-tests -p network-enforcement-tests --bins
    {{CARGO_DEBUG_ENV}} cargo build {{CARGO_BUILD_AH_CLI}} --bin ah

# Mutation-test the sandbox isolation modules (AH4 part 2). Mutates the
# filesystem write-policy planner and executor, the mount-API wrappers and the
# sandbox child's namespace, mount and hardening code; each mutant is
# judged by the in-process isolation suites (sandbox-fs, sandbox-core,
# sandbox-integration minus the orchestrator E2Es, which need separately built
# helper binaries). Out of scope: egress-allowlist code (EX8: nft rules, DNS
# filter, slirp) and `namespaces::NamespaceManager`, which only the host-side
# `Sandbox::start()` uses; the sandbox child creates its namespaces in
# `process/mod.rs`, which is in scope. Results land in target/mutants/mutants.out; the score and
# threshold are recorded in docs/Sandbox-Isolation-Testing.md.
# Slow (hours): run on demand or from the scheduled `Sandbox isolation
# mutants` workflow, not per PR.
# Runs under scripts/run-test-suite.sh like every other suite (the nextest
# setup script refuses to run otherwise). CARGO_TARGET_DIR is unset so each of
# cargo-mutants' scratch copies builds into its own target directory instead
# of contending for the shared one.
[positional-arguments]
mutants-sandbox-isolation *args:
    mkdir -p target/mutants
    "{{root-dir}}/scripts/run-test-suite.sh" env -u CARGO_TARGET_DIR cargo mutants --test-tool nextest --no-shuffle --output target/mutants \
        -p sandbox-fs -p sandbox-core \
        --test-package sandbox-fs --test-package sandbox-core --test-package sandbox-integration \
        -f crates/sandbox-fs/src/policy.rs \
        -f crates/sandbox-fs/src/mount_api.rs \
        -f crates/sandbox-core/src/process/fs_policy.rs \
        -f crates/sandbox-core/src/process/mod.rs \
        -E 'raise_net_admin_ambient|spawn_filtering_resolver|setup_egress_firewall|setup_dynamic_egress_firewall|load_nft_ruleset|wire_guest_resolv_conf|hide_nscd_socket|spawn_slirp4netns_with_fd|build_egress_nft_ruleset|default_dns_upstream|exec_command|fork_and_exec' \
        "$@" -- -E 'not test(/_enforcement_e2e$/)'

# Linux sandbox isolation suites (AH4 gate `t_ah_sandbox_isolation_confirmed`):
# process enumeration, signal/kill, same-port TCP+UDP, filesystem default-deny
# and no residue, via sandbox-core directly and via `ah sandbox`; and nested
# sandboxes (`--allow-nested-sandbox`, Local-Sandboxing-on-Linux §31). These
# suites fail -- they never skip -- when a prerequisite (user namespaces,
# cgroup delegation, a helper binary) is missing. See
# docs/Sandbox-Isolation-Testing.md.
[positional-arguments]
test-sandbox-isolation *args: build-sandbox-isolation-tests check-sandbox-musl
    CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} "{{root-dir}}/scripts/run-test-suite.sh" cargo nextest run --no-fail-fast -p sandbox-fs -p sandbox-core -p sandbox-integration "$@"
    CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} "{{root-dir}}/scripts/run-test-suite.sh" cargo nextest run --no-fail-fast -p ah-cli --test sandbox_isolation_linux --test sandbox_nested_linux --test sandbox_jobs_rest "$@"

# Build debugging enforcement test binaries (debugging_test_orchestrator, ptrace_tester, process_visibility_tester, mount_test)
build-debugging-test-binaries:
    cargo build {{CARGO_BUILD_DEBUGGING_ENFORCEMENT}}

# Build all test binaries needed for debugging enforcement tests
build-debugging-tests: build-sbx-helper build-debugging-test-binaries

# Build TUI test binaries
build-tui-test-binaries:
    cargo build {{CARGO_BUILD_TUI_TESTING}}

# Build FUSE test binaries (requires FUSE support)
# One lease for the script's six cargo builds, which run one after another.
build-fuse-test-binaries:
    {{ if os_family() == "windows" { "echo 'Skipping FUSE test binary build on Windows'" } else { rqj + " ./scripts/build-fuse-test-binaries.sh" } }}

# Build FUSE host binary (requires FUSE support)
build-fuse-host:
    ./scripts/build-fuse-host.sh

# Verify this host can run AgentHarborFS-FUSE in passthrough mode.
#
# Passthrough lets the kernel route read(2)/write(2) on a FUSE-served
# file descriptor directly to a backing file, bypassing the userspace
# FUSE daemon for hot I/O.  It's the canonical fix for the
# cross-process read-after-write race that surfaces as flaky
# `E0463: can't find crate` on the AgentHarborFS bench.  Requires Linux
# kernel >= 6.9 with `CONFIG_FUSE_PASSTHROUGH` and the daemon process
# holding `CAP_SYS_ADMIN` on its `/dev/fuse` fd.
#
# Exit code 0 = good to go; non-zero = something to fix.  When all
# prerequisites are satisfied the command also prints the env-var
# incantation needed to flip passthrough on at the next daemon
# restart.
#
# The check itself is read-only — it does not modify anything on the
# host.  Re-running after a kernel upgrade or `modprobe fuse` is safe.
user-fuse-setup:
    {{ if os_family() == "windows" { "echo 'FUSE passthrough is Linux-only; no setup needed on Windows.'" } else { "cargo build --quiet --release -p ah-cli && " + target_dir + "/release/ah system check-fuse-passthrough" } }}

# Install a worktree-scoped sudoers drop-in that lets the current user
# (or, equivalently, an AI coding agent acting on their behalf) start,
# stop and restart this worktree's ah-fs-snapshots-daemon without
# re-entering their password.  The drop-in names only root-owned copies
# installed in /usr/local/libexec/agent-harbor/iteration-<workspace-id>/
# (the lifecycle scripts, everything they source, and the release
# binaries built here), never a file in the checkout or its build
# directory, which any process running as you could rewrite.  The
# drop-in and directory names embed this worktree's workspace identifier
# (the one in the daemon's socket path), so worktrees keep independent
# rules.  Asks for your password.
#
# After running this, the following commands work without a password:
#   sudo /usr/local/libexec/agent-harbor/iteration-<workspace-id>/ah-iteration-daemon start
#   sudo /usr/local/libexec/agent-harbor/iteration-<workspace-id>/ah-iteration-daemon stop
#   sudo /usr/local/libexec/agent-harbor/iteration-<workspace-id>/ah-iteration-daemon restart
# They run the build installed here: rerun this recipe after rebuilding
# the daemon (that password prompt approves the new build).
#
# Use `just disable-agent-iteration-on-daemon` to remove the drop-in and
# the copies.
#
# NOT YET A SECURITY BOUNDARY: the root daemon this starts still lets any
# process running as you get root through its own socket API (a FUSE mount
# request that chowns any directory to you; a symlinked FUSE runtime
# directory). Until the daemon confines mount points and runtime
# directories in dev mode too, this drop-in amounts to passwordless root for
# every process running as you.
# See issues/2026-12-11-the-root-test-snapshots-daemon-writes-and-mounts-at-paths-in-the-developers-directories.org.
enable-agent-iteration-on-daemon:
    @cargo build --quiet --release --package ah-fs-snapshots-daemon --bins
    @cargo build --quiet --release --package agentharborfs-fuse-host --features fuse
    @scripts/manage-agent-iteration-sudoers.sh enable

# Remove the worktree-scoped sudoers drop-in installed by
# `enable-agent-iteration-on-daemon`, then its root-owned copies.
# Idempotent.
disable-agent-iteration-on-daemon:
    @scripts/manage-agent-iteration-sudoers.sh disable

# Install a sibling worktree-scoped sudoers drop-in granting
# passwordless use of a root-owned copy of scripts/ah-tracefs-kprobe.sh
# (installed in /usr/local/libexec/agent-harbor/bpf-debug-<workspace-id>/;
# kprobes on allowlisted FUSE functions only, reading no memory) and of
# `dmesg` without arguments.  Lets an AI coding agent attach the kprobes
# `docs/contributors/how-to-debug-fuse-passthrough.md` uses on the
# running `agentharborfs-fuse-host` without re-authenticating for every
# probe.  bpftrace, perf, bpftool, trace-cmd, cat and ls are not
# granted: with open arguments each runs commands or reads any file as
# root.  Run them with an interactive sudo.  Asks for your password.
#
# Complementary to `enable-agent-iteration-on-daemon`: that one lets
# the agent restart the daemon; this one lets it inspect what the
# kernel is doing to the daemon's FUSE host.  Enable both when
# actively debugging the race; disable when done.
enable-bpf-debug-on-daemon:
    @cargo build --quiet --release -p ah-fs-snapshots-daemon
    @scripts/manage-bpf-debug-sudoers.sh enable

# Remove the BPF-debug sudoers drop-in installed by
# `enable-bpf-debug-on-daemon`, then its root-owned helper.  Idempotent.
disable-bpf-debug-on-daemon:
    @scripts/manage-bpf-debug-sudoers.sh disable

# Verify that the generated agent-iteration and BPF-debug sudoers drop-ins
# name only root-owned installed copies with fixed arguments and keep no
# environment (scripts/check_sudoers_dropins.py), and that the kprobe helper
# refuses probes outside its allowlist. Needs no root; nothing is installed.
test-sudoers-dropins:
    python3 -m unittest scripts/test_check_sudoers_dropins.py

# Run basic filesystem smoke tests against a mounted FUSE filesystem
# Usage: just test-fuse-basic /mnt/agentharborfs
# Note: Mount the filesystem first with: just mount-fuse /mnt/agentharborfs
test-fuse-basic mountpoint:
    ./scripts/test-fuse-basic.sh "{{mountpoint}}"

# Mount the AgentHarborFS FUSE filesystem at a given mount point
# Usage: just mount-fuse /tmp/agentharborfs  (recommended for user mounting)
mount-fuse mountpoint:
    ./scripts/mount-fuse.sh "{{mountpoint}}"

# Unmount the AgentHarborFS FUSE filesystem from a given mount point
# Usage: just umount-fuse /tmp/agentharborfs
umount-fuse mountpoint:
    ./scripts/umount-fuse.sh "{{mountpoint}}"

# Automated mount/unmount cycle test harness (T2.1)
test-fuse-mount-cycle:
    ./scripts/test-fuse-mount-cycle.sh

# Mount failure handling scenarios (T2.2)
test-fuse-mount-failures:
    ./scripts/test-fuse-mount-failures.sh

# Concurrent mount harness (T2.4)
test-fuse-mount-concurrent:
    ./scripts/test-fuse-mount-concurrent.sh

# Basic filesystem operations (F3.1–T3.4)
test-fuse-basic-ops:
    ./scripts/test-fuse-basic-ops.sh

# Negative path/errno validation (F3.2)
test-fuse-negative-ops:
    ./scripts/test-fuse-negative-ops.sh

# Overlay semantics validation (F3.5)
test-fuse-overlay-ops:
    ./scripts/test-fuse-overlay-ops.sh

# Control plane integration (F4)
test-fuse-control-plane:
    ./scripts/test-fuse-control-plane.sh

# Extended attributes harness (F8.1)
test-fuse-xattrs:
    ./scripts/test-fuse-xattrs.sh

# Special file creation harness (F8.2)
test-fuse-mknod:
    ./scripts/test-fuse-mknod.sh

# Mount option harness (F8.3)
test-fuse-mount-options:
    ./scripts/test-fuse-mount-options.sh

# Advanced I/O harness (F8.4)
test-fuse-advanced-io:
    ./scripts/test-fuse-advanced-io.sh

# Performance benchmarks (F6)
test-fuse-performance:
    ./scripts/test-fuse-performance.sh

test-fuse-performance-release:
    FUSE_BUILD_PROFILE=release AGENTHARBORFS_FUSE_HOST_BIN="{{target_dir}}/release/agentharborfs-fuse-host" ./scripts/test-fuse-performance.sh

# Stress + fault-injection harness (F7)
test-fuse-stress-contract:
    ./scripts/test-fuse-stress-harness-contract.sh

test-fuse-stress: test-fuse-stress-contract
    ./scripts/test-fuse-stress.sh

# Security permission matrix harness (F10.3)
test-fuse-security-permissions:
    ./scripts/test-fuse-security-permissions.sh

# Security privilege escalation harness (F10.1)
test-fuse-security-privileges:
    ./scripts/test-fuse-security-privileges.sh

# Security input validation harness (F10.2)
test-fuse-security-input:
    ./scripts/test-fuse-security-input.sh

# Security sandbox boundary harness (T10.4)
test-fuse-security-sandbox:
    ./scripts/test-fuse-security-sandbox.sh

# Security robustness harness (T10.5)
test-fuse-security-robustness:
    ./scripts/test-fuse-security-robustness.sh

# Cross-version compatibility harness (F9)
test-fuse-compat:
    ./scripts/test-fuse-compat.sh

# CLI control plane parity harness (F15/T15.1)
# Requires: AgentHarborFS mounted with --allow-other, or run with sudo
test-agentharborfs-cli-parity:
    ./scripts/test-agentharborfs-cli-control-plane.sh

# CLI failure injection harness (F15/T15.2)
# Tests error handling when daemon stops mid-run or is unavailable
test-agentharborfs-cli-failure-injection:
    ./scripts/test-agentharborfs-cli-failure-injection.sh

# CLI SSZ schema validation tests (F15/T15.3)
# Validates CLI request builders against agentharborfs-control.request.logical.json
test-agentharborfs-cli-schema:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo test -p ah-cli --test cli_request_builders_test

# Run all F15 CLI control plane tests
test-agentharborfs-cli-all: test-agentharborfs-cli-parity test-agentharborfs-cli-failure-injection test-agentharborfs-cli-schema

# F16 AgentHarborFS sandbox integration tests
# Requires: AgentHarborFS daemon running (just start-ah-fs-snapshots-daemon)
test-agentharborfs-sandbox:
    cargo build -p ah-cli
    ./scripts/test-agentharborfs-sandbox.sh

# macOS Approach 1 E2E tests (requires running daemon)
test-macos-interpose-e2e:
    cargo build -p ah-cli
    ./scripts/test-macos-interpose-e2e.sh

# F19 user-mode restart/orphan cleanup harness (no sudo required)
test-agentharborfs-user-restart:
    ./scripts/test-agentharborfs-user-restart.py

# Run all F16 sandbox tests
test-agentharborfs-sandbox-all: test-agentharborfs-sandbox

# Run AgentHarborFS provider tests using FUSE transport (requires macFUSE on macOS)
# This runs the provider matrix test in FUSE mode instead of interpose mode.
# Prerequisites: macFUSE installed (macOS), or libfuse (Linux)
test-agentharborfs-fuse: build-fuse-test-binaries
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} AGENTHARBORFS_TRANSPORT=fuse cargo nextest run -p ah-fs-snapshots provider_core_behavior_agentharborfs

# Run shared AgentHarborFS integration tests against both Interpose and FUSE backends
# These tests execute filesystem-agnostic test commands (basic-open, directory-ops, etc.)
# against both transport modes, ensuring consistent behavior across backends.
# Prerequisites:
#   - Interpose mode (macOS): agentharborfs-daemon and libagentharborfs_interpose_shim.dylib built
#   - FUSE mode: macFUSE installed and agentharborfs-fuse-host built with --features fuse
test-agentharborfs-shared: build-interpose-test-binaries build-fuse-test-binaries
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p agentharborfs --test shared_fs_tests

# Run AgentHarborFS shared tests with FSKit transport (macOS 15.4+ only, requires FSKit extension)
# FSKit tests don't need build-fuse-test-binaries or build-interpose-test-binaries
# because FSKit uses in-process mounting with no daemon or shim
test-agentharborfs-fskit:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} AGENTHARBORFS_TRANSPORT=fskit cargo nextest run -p agentharborfs --test shared_fs_tests

# Run AgentHarborFS provider tests with FSKit transport (macOS 15.4+ only)
test-agentharborfs-fskit-provider:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} AGENTHARBORFS_TRANSPORT=fskit cargo nextest run -p ah-fs-snapshots provider_core_behavior_agentharborfs

# Run all AgentHarborFS transport-specific tests
test-agentharborfs-all-transports: test-agentharborfs-fuse test-agentharborfs-shared
    @echo "Note: FSKit tests require macOS 15.4+ with extension enabled."
    @echo "Run 'just test-agentharborfs-fskit' separately if FSKit is available."

# Run all FUSE tests (requires sudo)
# This runs all FUSE harness tests and the full pjdfstest suite
test-fuse-all:
    @echo "🧪 Running comprehensive FUSE test suite..."
    @echo "📋 Running FUSE harness tests..."
    just test-fuse-mount-cycle
    just test-fuse-mount-failures
    just test-fuse-mount-concurrent
    just test-fuse-basic-ops
    just test-fuse-negative-ops
    just test-fuse-overlay-ops
    just test-fuse-control-plane
    just test-fuse-xattrs
    just test-fuse-mknod
    just test-fuse-mount-options
    just test-fuse-advanced-io
    just test-fuse-security-permissions
    just test-fuse-security-privileges
    just test-fuse-security-input
    just test-fuse-security-sandbox
    just test-fuse-security-robustness
    just test-fuse-stress
    just test-fuse-compat
    @echo "📋 Running full pjdfstest suite..."
    just test-pjdfstest-full
    @echo "✅ All FUSE tests completed!"

# Setup comprehensive pjdfstest suite with test files
# Usage: just setup-pjdfstest-suite
# See docs/PJDFSTest-Guide.md for detailed usage instructions
setup-pjdfstest-suite:
    ./scripts/setup-pjdfstest.sh

# List available pjdfstest categories
# Usage: just list-pjdfstest-categories
list-pjdfstest-categories:
    ./scripts/run-pjdfstest.sh --list

# Advanced pjdfstest targets (for manual filesystem mounting)

# Run pjdfstest suite against a mounted FUSE filesystem (advanced usage)
# Usage: just run-pjdfstest [options] <mountpoint> [test-paths...]
# Prerequisites: Mount filesystem first with just mount-fuse (or use auto-mount options)
# Examples:
#   just run-pjdfstest /tmp/agentharborfs                    # Run all tests
#   just run-pjdfstest /tmp/agentharborfs unlink/            # Run unlink category
#   just run-pjdfstest -q /tmp/agentharborfs chmod/ chown/   # Run multiple categories quietly
#   just run-pjdfstest --auto-mount /tmp/agentharborfs       # Auto-mount and run all tests
run-pjdfstest *all_args:
    #!/usr/bin/env bash
    # Pass all arguments directly to the script (it handles the parsing)
    ./scripts/run-pjdfstest.sh {{all_args}}

# Essential pjdfstest targets (auto-mount by default)

# Run individual test file (auto-mounts if needed, most common for debugging)
# Usage: just pjdfs-file <test-file> [mountpoint]
# Example: just pjdfs-file unlink/00.t
pjdfs-file test_file mountpoint="/tmp/agentharborfs":
    ./scripts/run-pjdfstest.sh "{{mountpoint}}" "{{test_file}}"

# Run test category (auto-mounts if needed, for category-level debugging)
# Usage: just pjdfs-cat <category> [mountpoint]
# Example: just pjdfs-cat unlink
pjdfs-cat category mountpoint="/tmp/agentharborfs":
    ./scripts/run-pjdfstest.sh "{{mountpoint}}" "{{category}}/"

# Dedicated harness that sets up pjdfstest, mounts AgentHarborFS, runs the
# entire suite with logging/JSON summary, and unmounts on completion.
# Usage: just test-pjdfstest-full [/tmp/agentharborfs]
test-pjdfstest-full mountpoint="/tmp/agentharborfs":
    ./scripts/test-pjdfstest-full.sh "{{mountpoint}}"

# Run complete pjdfstest workflow: setup (if needed), mount, test, unmount
# Usage: just test-pjdfstest-suite [mountpoint]
#   mountpoint: Mount point for the filesystem (default: /tmp/agentharborfs)
# This runs the full pjdfstest suite (all test categories)
test-pjdfstest-suite mountpoint="/tmp/agentharborfs":
    ./scripts/run-pjdfstest.sh --auto-setup --auto-mount --build-binaries "{{mountpoint}}"

# Build all TUI test binaries needed for TUI testing
build-tui-tests: build-tui-test-binaries

# ==========================================
# Headless GUI Testing (Xvfb/Wayland)
# ==========================================

# Test that Xvfb infrastructure works correctly
# Verifies: Xvfb starts, DISPLAY is set, xdpyinfo can query the display
test-xvfb-infrastructure:
    output="$(./scripts/xvfb-run-test.sh xdpyinfo 2>/dev/null)" && echo "$output" | grep -q "dimensions:" && echo "✅ Xvfb infrastructure test passed"

# Run a command in Xvfb virtual display
# Usage: just xvfb-run <command> [args...]
xvfb-run *args:
    ./scripts/xvfb-run-test.sh {{args}}

# Run a command in Xvfb with video recording
# Usage: just xvfb-run-record <command> [args...]
xvfb-run-record *args:
    ./scripts/xvfb-run-test.sh --record {{args}}

# Run a command in Xvfb with video streaming to player
# Usage: just xvfb-run-stream <command> [args...]
xvfb-run-stream *args:
    ./scripts/xvfb-run-test.sh --stream {{args}}

# Test that Wayland infrastructure works correctly
# Verifies: Weston starts, WAYLAND_DISPLAY is set, wayland-info can query the compositor
test-wayland-infrastructure:
    output="$(./scripts/wayland-run-test.sh wayland-info 2>/dev/null)" && echo "$output" | grep -q "interface:" && echo "✅ Wayland infrastructure test passed"

# Run a command in headless Wayland compositor
# Usage: just wayland-run <command> [args...]
wayland-run *args:
    ./scripts/wayland-run-test.sh {{args}}

# Run a command in Wayland with video recording
# Usage: just wayland-run-record <command> [args...]
wayland-run-record *args:
    ./scripts/wayland-run-test.sh --record {{args}}

# Run a command in Wayland with video streaming to player
# Usage: just wayland-run-stream <command> [args...]
wayland-run-stream *args:
    ./scripts/wayland-run-test.sh --stream {{args}}

# Run ALL GUI multiplexer tests in a SINGLE Xvfb session (one server, one recording)
# This is the RECOMMENDED way to run GUI tests in CI and for full test runs
# Runs kitty, WezTerm, and Tilix tests sequentially in one Xvfb instance
# The wrapper script handles X11 environment setup automatically
# Tests are in the `gui` module and selected via regex filter
# Usage: just test-mux-gui-all           # Run tests in Xvfb
#        just test-mux-gui-all --record  # Run tests with video recording
[positional-arguments]
test-mux-gui-all *args:
    "{{ root-dir }}/scripts/run-test-suite.sh" ./scripts/xvfb-run-test.sh "$@" cargo test -p ah-mux --features testing --test integration_tests -- --nocapture --test-threads=1 gui::

# Run ALL GUI multiplexer tests in LOCAL desktop session (for debugging)
# This will spawn windows on your current display - useful for observing test behavior
# Does NOT use Xvfb - runs tests directly on your X11/Wayland display
# Tests are in the `gui` module and selected via regex filter
# WARNING: Test windows will be visible and may interfere with other desktop activities
test-mux-gui-all-local:
    "{{ root-dir }}/scripts/run-test-suite.sh" cargo test -p ah-mux --features testing --test integration_tests -- --nocapture --test-threads=1 gui::

# Run ALL terminal multiplexer tests (PTY-based, no display needed)
# Tests tmux, GNU Screen, and Zellij sequentially without any X11/Wayland
# These are pure PTY-based multiplexers that work in headless environments
# Tests are in the `pty` module and selected via regex filter
test-mux-pty-all:
    "{{ root-dir }}/scripts/run-test-suite.sh" env DISPLAY= cargo test -p ah-mux --features testing --test integration_tests -- --nocapture --test-threads=1 pty::

# Run ALL Wayland multiplexer tests in a SINGLE headless Wayland session
# Currently only WezTerm supports Wayland (Kitty and Tilix are X11-only)
# Uses Weston compositor for basic tests, Sway compositor for recording
# Tests are in the `gui` module and selected via regex filter
# Usage: just test-mux-wayland-all                      # Run tests in headless Wayland (Weston)
#        just test-mux-wayland-all --record             # Run tests with video recording (Sway)
#        just test-mux-wayland-all --compositor sway    # Force Sway compositor
#        just test-mux-wayland-all --compositor cage    # Force Cage compositor
[positional-arguments]
test-mux-wayland-all *args:
    "{{ root-dir }}/scripts/run-test-suite.sh" ./scripts/wayland-run-test.sh "$@" cargo test -p ah-mux --features testing --test integration_tests -- --nocapture --test-threads=1 gui::test_wezterm

# Run Wayland tests with a specific compositor (convenience targets)
# Sway: Has active render loop, best for recording (uses wlr-screencopy)
# Weston: Lightweight, good for basic tests, no wlr-screencopy support
# Cage: Kiosk mode, has damage-based rendering issues in headless mode
[positional-arguments]
test-mux-wayland-sway *args:
    "{{ root-dir }}/scripts/run-test-suite.sh" ./scripts/wayland-run-test.sh --compositor sway "$@" cargo test -p ah-mux --features testing --test integration_tests -- --nocapture --test-threads=1 gui::test_wezterm

[positional-arguments]
test-mux-wayland-weston *args:
    "{{ root-dir }}/scripts/run-test-suite.sh" ./scripts/wayland-run-test.sh --compositor weston "$@" cargo test -p ah-mux --features testing --test integration_tests -- --nocapture --test-threads=1 gui::test_wezterm

[positional-arguments]
test-mux-wayland-cage *args:
    "{{ root-dir }}/scripts/run-test-suite.sh" ./scripts/wayland-run-test.sh --compositor cage "$@" cargo test -p ah-mux --features testing --test integration_tests -- --nocapture --test-threads=1 gui::test_wezterm

# Run ALL multiplexer tests (GUI in Xvfb + PTY without display)
# This is the master target that runs the complete multiplexer test suite
# GUI tests run in a single Xvfb session, PTY tests run without display
# Usage: just test-mux-all           # Run all tests
#        just test-mux-all --record  # Run all tests with GUI recording
[positional-arguments]
test-mux-all *args:
    @echo "========================================="
    @echo "Running GUI tests in Xvfb..."
    @echo "========================================="
    just test-mux-gui-all "$@"
    @echo ""
    @echo "========================================="
    @echo "Running PTY tests..."
    @echo "========================================="
    just test-mux-pty-all

# Individual test targets (for single-test debugging)
# NOTE: For full test runs, prefer test-mux-gui-all which runs all GUI tests
#       in a single Xvfb session instead of launching separate Xvfb instances

# Run kitty comprehensive test inside Xvfb (M1: Kitty in Xvfb)
# Tests all kitty multiplexer operations in headless X11 environment
# The wrapper script handles X11 environment setup automatically
# This runs both the integration test (gui::) AND the unit tests from kitty::tests::gui module
test-mux-kitty:
    "{{ root-dir }}/scripts/run-test-suite.sh" ./scripts/xvfb-run-test.sh bash -c 'cargo test -p ah-mux --features testing --test integration_tests -- --include-ignored --nocapture gui::test_kitty && cargo nextest run -p ah-mux --run-ignored=only -E "test(/kitty::tests::gui/)"'

# Run WezTerm comprehensive test inside Xvfb (M2: WezTerm in Xvfb)
# Tests all WezTerm multiplexer operations in headless X11 environment
# The wrapper script handles X11 environment setup automatically
# This runs both the integration test (gui::) AND the unit tests from wezterm::tests::gui module
test-mux-wezterm:
    "{{ root-dir }}/scripts/run-test-suite.sh" ./scripts/xvfb-run-test.sh bash -c 'cargo test -p ah-mux --features testing --test integration_tests -- --include-ignored --nocapture gui::test_wezterm && cargo nextest run -p ah-mux --run-ignored=only -E "test(/wezterm::tests::gui/)"'

# Run Tilix comprehensive test inside Xvfb (M3: Tilix in Xvfb)
# Tests all Tilix multiplexer operations in headless X11 environment
# The wrapper script handles X11 environment setup automatically
test-mux-tilix:
    "{{ root-dir }}/scripts/run-test-suite.sh" "{{ root-dir }}/scripts/rust-test-binary-env.sh" "{{ root-dir }}/scripts/xvfb-run-test.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{ root-dir }}" {{ CARGO_DEBUG_ENV }} cargo nextest run -p ah-mux --profile single --features testing --test integration_tests -E "test(/^tests::gui::test_tilix_comprehensive$/)"'

# Run tmux comprehensive test WITHOUT X11/Xvfb (M4: Terminal-only multiplexers)
# tmux is a PTY-based terminal multiplexer that does NOT need any display server
# Explicitly unset DISPLAY to prove it works without X11
test-mux-tmux:
    "{{ root-dir }}/scripts/run-test-suite.sh" env DISPLAY= cargo test -p ah-mux --features testing --test integration_tests -- --include-ignored --nocapture pty::test_tmux

# Run GNU Screen comprehensive test WITHOUT X11/Xvfb (M4: Terminal-only multiplexers)
# screen is a PTY-based terminal multiplexer that does NOT need any display server
# Explicitly unset DISPLAY to prove it works without X11
test-mux-screen:
    "{{ root-dir }}/scripts/run-test-suite.sh" env DISPLAY= cargo test -p ah-mux --features testing --test integration_tests -- --include-ignored --nocapture pty::test_screen

# Run Zellij comprehensive test WITHOUT X11/Xvfb (M5: Terminal multiplexers - Zellij)
# zellij is a PTY-based terminal multiplexer that does NOT need any display server
# Explicitly unset DISPLAY to prove it works without X11
test-mux-zellij:
    "{{ root-dir }}/scripts/run-test-suite.sh" env DISPLAY= cargo test -p ah-mux --features testing --test integration_tests -- --include-ignored --nocapture pty::test_zellij

# Run WezTerm comprehensive test inside headless Wayland (M9: WezTerm in Wayland)
# Tests all WezTerm multiplexer operations in headless Wayland environment
# The wrapper script handles Wayland environment setup automatically
test-mux-wezterm-wayland:
    "{{ root-dir }}/scripts/run-test-suite.sh" ./scripts/wayland-run-test.sh cargo test -p ah-mux --features testing --test integration_tests -- --include-ignored --nocapture gui::test_wezterm

# Run bounded helper/teardown regressions serially without a workspace prebuild.
test-cgroup-safety:
    just test-rust-package-focused cgroup-enforcement-tests \
      --lib --test safety_regressions

# Build only the owning helpers, then run the single delegated cgroup E2E.
test-cgroup-enforcement-e2e:
    just build-cgroup-tests
    just test-rust-package-focused cgroup-enforcement-tests \
      --test enforcement_e2e

# Run cgroup safety proof before the resource-pressure E2E.
test-cgroups:
    just test-cgroup-safety
    just test-cgroup-enforcement-e2e

# Install Script Generation
# ==========================

# Generate the bundled install script served at https://install.agent-harbor.com
# (scripts/bundle-install-script.sh): a POSIX sh entry, then install/lib/common.sh,
# install/install-native.sh and install/install.sh. It embeds nothing built at
# bundle time except its provenance (GIT_COMMIT_SHA, GIT_PR_URL).
#
# Usage:
#   just generate-install-script                    # Use default output dir
#   just generate-install-script ./output           # Custom output dir
generate-install-script OUTPUT_DIR="apps/docs.agent-harbor.com/public":
    ./scripts/bundle-install-script.sh "{{OUTPUT_DIR}}"

# Agent Harbor Dev Site Development Targets
# ==========================================

# Build Agent Harbor Docs site (Next.js static export + Pagefind index)
docs-site-build:
    yarn workspace @agent-harbor/docs.agent-harbor.com run build

# Verify links in editor-support docs
verify_docs_site_lychee:
    yarn workspace @agent-harbor/docs.agent-harbor.com run verify:links

# Verify Pagefind returns editor-support docs for required queries
verify_docs_search_indexing:
    yarn workspace @agent-harbor/docs.agent-harbor.com run verify:search

# Build Agent Harbor Dev site (Next.js static export)
website-build:
    yarn workspace @agent-harbor/agent-harbor.com run build

# Run Agent Harbor Dev site development server
website-dev:
    yarn workspace @agent-harbor/agent-harbor.com run dev

# Lint Agent Harbor Dev site
website-lint:
    yarn workspace @agent-harbor/agent-harbor.com run lint

# WebUI Development Targets
# ========================

# Build shared JS libraries that the WebUI depends on
webui-build-libs:
    yarn workspace @agent-harbor/rest-client run build
    yarn workspace @agent-harbor/sse-client run build
    yarn workspace @agent-harbor/webui-shared run build

# One-time bootstrap publish of @agent-harbor/rest-client to npm.
# CI (publish-rest-client.yml in agent-harbor-public) uses OIDC trusted publishing,
# but a Trusted Publisher cannot be configured until the package exists — so the
# FIRST publish must be done manually with this target. Thereafter CI publishes
# automatically with no token.
#
# npm versions are IMMUTABLE (a published version can never be overwritten), so this
# publishes a throwaway 0.0.0 under the `bootstrap` dist-tag — NOT `latest`. Real
# releases (scripts/bump-version.sh) publish proper versions to `latest`, so nobody
# ever installs 0.0.0 by default and there is no version collision. You may later run:
#   npm deprecate @agent-harbor/rest-client@0.0.0 "bootstrap placeholder"
#
# `npm` cannot run inside this yarn-berry workspace (it rejects sibling `workspace:*`
# deps), so — exactly like the CI publish does — we copy the built package to a
# standalone temp dir and publish from there. The source tree is never modified.
#
# Prerequisites: the `agent-harbor` npm org must exist, and you must be logged in
# (`npm login`) as a member with publish rights + 2FA. Pass --otp on the command
# line to avoid the interactive prompt, e.g.:
#   just publish-rest-client-bootstrap --otp=123456
# See docs/contributors/how-to-set-up-npm-publishing.md.
publish-rest-client-bootstrap *args:
    yarn workspace @agent-harbor/rest-client run build
    rm -rf /tmp/ah-rest-client-bootstrap
    rsync -a --exclude node_modules --exclude .yarn --exclude '*.bak' js-libs/rest-client/ /tmp/ah-rest-client-bootstrap/
    cd /tmp/ah-rest-client-bootstrap && npm version 0.0.0 --no-git-tag-version --allow-same-version >/dev/null && npm publish --access public --tag bootstrap {{args}}

# Build the VS Code extension VSIX package.
ide-build-vscode-vsix:
    yarn workspace agent-harbor-vscode-extension run vscode:package

# Run warning-only Editor Support benchmark smoke/full profiles.
# Set AH_IDE_BENCH_FULL=1 for the 30-sample cold-start and 50x100x300s stress profile.
[positional-arguments]
ide-bench-emacs-cold-start *args:
    just test-rust-single bench_emacs_cold_start "$@"

[positional-arguments]
ide-bench-neovim-cold-start *args:
    just test-rust-single bench_neovim_cold_start "$@"

[positional-arguments]
ide-bench-stress *args:
    just test-rust-single bench_stress_50_tasks "$@"

[positional-arguments]
ide-bench-rust *args:
    just ide-bench-emacs-cold-start "$@"
    just ide-bench-neovim-cold-start "$@"
    just ide-bench-stress "$@"

ide-bench-vscode-cold-start:
    yarn workspace agent-harbor-vscode-extension run test:wdio:bench:cold-start

# Validate, package, and publish the VS Code extension to VS Marketplace and Open VSX.
ide-publish-vscode *args:
    node scripts/ide-publish-vscode.cjs {{args}}

# `--check` validates both trees without cloning, `--dry-run` also clones and
# prints the diff, no argument publishes. See ide-plugins/mirrors/README.md.
[doc('Publish the Neovim and Emacs plugins to their generated mirror repositories')]
ide-publish-editor-mirrors *args:
    node scripts/ide-publish-editor-mirrors.cjs {{args}}

# Builds both mirror trees, loads every Lua module, byte-compiles every Elisp
# file, and checks the headers MELPA requires. Pushes nothing.
[doc('CI gate for the editor plugin mirrors')]
ide-check-editor-mirrors:
    node scripts/ide-publish-editor-mirrors.cjs --check

# Build WebUI application (SSR mode - default for development/testing)
webui-build: webui-build-libs
    yarn workspace ah-webui-ssr-sidecar run build

# Build/test the public platform-contract seam with the private platform
# workspace present, absent, or both. This is the runnable M0a matrix used by
# .github/workflows/webui-tests.yml.
webui-build-matrix mode="both":
    ./scripts/webui-build-matrix.sh {{mode}}

# Build the SEPARATE admin-plane artifact (M12). Distinct deployable + origin
# from the tenant WebUI; emits to webui/admin/dist.
webui-admin-build:
    ./scripts/webui-admin-build.sh

# An Extension's MCP server reaches a session under a tool allow-list through
# the session's own --mcp-config, and no other MCP server does (user
# configuration, a repository's .mcp.json, the session home); a repository's
# tracked .mcp.json is left byte-identical; a task naming a missing Extension is
# refused. Runs a real `ah server` and `ah agent start` with the real Claude
# Code and a scripted model, `llm-api-proxy test-server` playing a scenario
# (see the script's header). AH_BIN names the `ah` binary; `llm-api-proxy` is
# LLM_API_PROXY, else the one beside AH_BIN, else on PATH; ROOT, when set, is
# the scratch root (never under /tmp).
t_only_the_sessions_mcp_servers_reach_an_allow_listed_agent:
    python3 tests/extension-mcp-session-config/t_only_the_sessions_mcp_servers_reach_an_allow_listed_agent.py --ah "${AH_BIN:-}" ${ROOT:+--root "$ROOT"}

# Reject floating registry dependencies in deployable WebUI manifests.
test-dependency-manifest-contract:
    python3 tests/dependency_manifest_contract.py

# Guard that cfg(ah_shim_own_strip_macos) stays unset in default repo configs and build scripts.
test-shim-own-strip-macos-cfg-guard:
    python3 tests/shim_own_strip_macos_cfg_guard_test.py

# Build WebUI application in static mode for Electron embedding
webui-build-static:
    WEBUI_BUILD_MODE=static yarn workspace ah-webui-ssr-sidecar run build

# Build the Rust backends the E2E harness starts: the mock REST API and the
# admin/portal API. start-servers.sh launches mock_server and ah-admin-api from
# CARGO_TARGET_DIR (or target/); the latter serves /admin and /portal, which the
# SolidStart dev server proxies to (see webui/app/app.config.ts).
#
# `ah` is built here too, even though start-servers.sh never launches it:
# complete-rest-m66-task-details-ah-browser.spec.ts shells out to it, and its
# `cargo run --bin ah` fallback would otherwise link the binary *between*
# seeding the shared `default` mock tenant and navigating. On a cold tree that
# is a ~3min window, and the M66 fixtures must live in `default` because the
# /tasks/:id route does not propagate `?org_id=`, so any parallel spec's
# TestContext.cleanup() resets the tenant and wipes them mid-window.
webui-build-mock:
    cargo build -p ah-rest-server --bin mock_server
    # `ah-admin-api` is a member of the COMMERCIAL workspace (phase 3 of the
    # parent -> platform dependency inversion), so it needs its own manifest.
    # CARGO_TARGET_DIR is pinned to the directory start-servers.sh resolves —
    # `${CARGO_TARGET_DIR:-$REPO_ROOT/target}/debug/ah-admin-api` — because a
    # second Cargo workspace otherwise writes to `platform/target` and the
    # launcher's preflight would report the binary missing.
    CARGO_TARGET_DIR="{{target_dir}}" cargo build \
        --manifest-path "{{commercial-manifest}}" -p ah-admin-api --bin ah-admin-api
    # The breakage ingest + triage service (BI6): start-servers.sh runs its
    # serve-ingest and serve-triage processes for the admin breakage spec.
    CARGO_TARGET_DIR="{{target_dir}}" cargo build \
        --manifest-path "{{commercial-manifest}}" -p ah-breakage-ingest --bin ah-breakage-ingest
    cargo build -p ah-cli --bin ah

# Exercise E2E harness path resolution, lock cleanup, and browser provisioning
# policy without real browsers or live Rust backends.
webui-test-harness-paths:
    ./webui/e2e-tests/test-start-servers-paths.sh

# Run WebUI development server
webui-dev:
    yarn workspace ah-webui-ssr-sidecar run dev

# Run Rust mock REST API server (port 3001)
webui-mock-server:
    cargo run -p ah-rest-server --bin mock_server -- --bind 127.0.0.1:3001 --cors

# Start Storybook development server for component exploration.
# Uses a PID file so multiple worktrees each get their own instance
# on a dynamically allocated port. Re-running the command when
# Storybook is already alive just opens the browser.
webui-storybook: webui-build-libs
    ./scripts/webui-storybook-dev.sh

# Check that Storybook's preview builds: a static build into a temporary
# directory that fails on any build error and on Vite's "@import must precede
# all other statements" (which otherwise only warns while it drops the later
# imports from app.css). Heavy (several GB of memory): run it on a host with
# room, not alongside other builds. The fast guard for the import order is
# webui/app/src/architecture/app-css-imports.test.ts.
webui-storybook-build-check: webui-build-libs
    #!/usr/bin/env bash
    set -euo pipefail
    out=$(mktemp -d)
    log="$out/build.log"
    trap 'rm -rf "$out"' EXIT
    if ! (cd webui/app && yarn exec storybook build --test --quiet -o "$out/static") > "$log" 2>&1; then
        tail -n 60 "$log"
        echo "webui-storybook-build-check: storybook build failed" >&2
        exit 1
    fi
    if grep -q '@import must precede' "$log"; then
        grep -n '@import must precede' "$log" | head -n 20
        echo "webui-storybook-build-check: an @import follows another statement; Vite drops it" >&2
        exit 1
    fi
    test -f "$out/static/iframe.html"
    echo "webui-storybook-build-check: the preview builds"

# Capture Storybook screenshots for visual design review. Review groups
# (webui/app/scripts/design-review-groups.ts) capture stories x sizes x themes
# into ~/.cache/ah/design-captures/<round>/ with a manifest.json; popup-open
# stories are captured after their play function. A picture already in the
# round (same story, size, theme, window controls) is hard-linked, not shot
# again (--no-reuse re-shoots); --chunk <i>/<n> takes one of n slices so a run
# stays under ~150 s, and chunks may run concurrently into one round;
# --window-controls macos draws the macOS app's traffic lights over full-page
# stories with the production safe area (WUI-SH-9). Examples:
#   just webui-screenshot-stories --list-groups --storybook-url http://127.0.0.1:6062
#   just webui-screenshot-stories --group popups --sizes 1280,1600 --themes dark,light --round r1 --storybook-url ...
#   just webui-screenshot-stories --group shell --round r1 --chunk 2/3 --storybook-url ...
#   just webui-screenshot-stories --group themes --window-controls macos --round r1 --storybook-url ...
#   just webui-screenshot-stories --group shell --dry-run
#   just webui-screenshot-stories --view pages --size desktop   # the original view groups
webui-screenshot-stories *args:
    cd webui/app && npx tsx scripts/capture-storybook-screenshots.ts {{args}}

# Measure how quickly stories populate under simulated network profiles
# (WTA-AREQ12): opens each story against a running Storybook and prints the
# readiness marks as JSON. Example:
#   just webui-measure-readiness --story pages-home--default --profile slow-3g
webui-measure-readiness *args:
    cd webui/app && npx tsx scripts/measure-story-readiness.ts {{args}}

# Capture Slint Tier-1 launcher screenshots for visual design review
launcher-screenshot-stories output="target/visual-captures/launcher":
    ./scripts/capture-launcher-visuals.sh "{{output}}"

# Build "Agent Harbor Background Process.app" (Tier 1 in its macOS app bundle, ad hoc
# signed) for development: notifications and the microphone prompt need the
# bundle identity. Releases assemble it in electron-app/build-resources/afterPack.cjs.
# Output: target/background-app/<profile>/Agent Harbor Background Process.app
background-app profile="debug":
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ "$(uname)" != Darwin ]]; then echo "background-app is macOS-only" >&2; exit 1; fi
    flag=()
    if [[ "{{profile}}" == release ]]; then flag=(--release); fi
    cargo build "${flag[@]}" --package ah-background
    meta=$(cargo metadata --format-version 1 --no-deps)
    target_dir=$(jq -r .target_directory <<<"$meta")
    version=$(jq -r '.packages[] | select(.name == "ah-background") | .version' <<<"$meta")
    app=$(crates/ah-background/macos/make-app-bundle.sh "$target_dir/{{profile}}/ah-background" \
      "target/background-app/{{profile}}" "$version" electron-app/assets/icon.icns)
    # No hardened runtime: its library validation rejects the Nix-store
    # dylibs a development build links (release builds are portable).
    codesign --force --sign - \
      --entitlements crates/ah-background/macos/entitlements.plist "$app"
    echo "$app"

# Build Storybook as a static site for deployment preview
# Output: webui/app/storybook-static/
webui-storybook-build: webui-build-libs
    yarn workspace ah-webui-ssr-sidecar run build:storybook

# Lint all WebUI projects
webui-lint:
    yarn workspace ah-webui-ssr-sidecar run lint
    yarn workspace ah-webui-e2e-tests run lint

# Type check all WebUI projects
webui-type-check: webui-build-libs
    yarn workspace ah-webui-ssr-sidecar run type-check

# Check for unused files/exports/dependencies in WebUI projects
webui-knip:
    yarn workspace ah-webui-ssr-sidecar run knip
    yarn workspace shared run knip

# Check TypeScript type coverage in WebUI projects
webui-type-coverage:
    yarn workspace ah-webui-ssr-sidecar run type-coverage
    yarn workspace shared run type-coverage

# Format all WebUI projects
webui-format:
    yarn workspace ah-webui-ssr-sidecar run format
    yarn workspace ah-webui-e2e-tests run format

# Run WebUI E2E tests
webui-test-unit: webui-build-libs
    yarn workspace ah-webui-ssr-sidecar run test:run

[positional-arguments]
webui-test *args: webui-build-libs webui-build-mock
    cd webui/e2e-tests && {{rq-webui}} ./start-servers.sh "$@"

# Run WebUI E2E tests in headless X11 (Xvfb)
# Uses virtual framebuffer for running Playwright tests without a display
# Supports video recording and live streaming
# Usage: just webui-test-xvfb                    # Run tests in headless X11
#        just webui-test-xvfb --record           # Run tests with video recording (30 FPS)
#        just webui-test-xvfb --stream           # Run tests with live streaming to mpv
[positional-arguments]
webui-test-xvfb *args: webui-build-libs webui-build-mock
    {{rq-webui}} ./scripts/xvfb-run-test.sh "$@" bash -c "cd webui/e2e-tests && ./start-servers.sh"

# Run WebUI E2E tests in headless Wayland
# Uses nested Wayland compositor (Weston/Sway/Cage) for running Playwright tests
# Chromium requires --ozone-platform=wayland flag (handled in playwright.config.ts)
# Usage: just webui-test-wayland                    # Run tests in headless Wayland (Weston)
#        just webui-test-wayland --record           # Run tests with video recording (Sway)
#        just webui-test-wayland --compositor sway  # Force Sway compositor
#        just webui-test-wayland --compositor cage  # Force Cage compositor
[positional-arguments]
webui-test-wayland *args: webui-build-libs webui-build-mock
    {{rq-webui}} ./scripts/wayland-run-test.sh "$@" bash -c "cd webui/e2e-tests && ./start-servers.sh"

# Run WebUI tests in Wayland with specific compositor (convenience targets)
# Sway: Has active render loop, best for recording (uses wlr-screencopy)
# Weston: Lightweight, good for basic tests, no wlr-screencopy support
# Cage: Kiosk mode, has damage-based rendering issues in headless mode
[positional-arguments]
webui-test-wayland-sway *args: webui-build-libs webui-build-mock
    {{rq-webui}} ./scripts/wayland-run-test.sh --compositor sway "$@" bash -c "cd webui/e2e-tests && ./start-servers.sh"

[positional-arguments]
webui-test-wayland-weston *args: webui-build-libs webui-build-mock
    {{rq-webui}} ./scripts/wayland-run-test.sh --compositor weston "$@" bash -c "cd webui/e2e-tests && ./start-servers.sh"

[positional-arguments]
webui-test-wayland-cage *args: webui-build-libs webui-build-mock
    {{rq-webui}} ./scripts/wayland-run-test.sh --compositor cage "$@" bash -c "cd webui/e2e-tests && ./start-servers.sh"

# Run WebUI E2E tests with video recording (default: Xvfb)
# Automatically enables recording and saves video to test-output/
# Useful for debugging test failures and visual regression testing
[positional-arguments]
webui-test-headless-record *args: webui-build-libs webui-build-mock
    {{rq-webui}} ./scripts/xvfb-run-test.sh --record "$@" bash -c "cd webui/e2e-tests && ./start-servers.sh"

# Run WebUI E2E tests in CI mode (headless with recording on failure)
# This is the recommended target for CI/CD pipelines
# Records video automatically for failed tests, keeps logs minimal on success
[positional-arguments]
webui-test-ci *args: webui-build-libs webui-build-mock
    {{rq-webui}} ./scripts/xvfb-run-test.sh --record "$@" bash -c "cd webui/e2e-tests && ./start-servers.sh"

# Run only API contract tests (mock server only)
webui-test-api: webui-build-mock
    process-compose up --tui=false --no-server api-tests

# Build WebUI SSR server (SolidStart)
webui-build-ssr:
    yarn workspace ah-webui-ssr-sidecar run build

# Start WebUI with mock server for manual testing (cycles through 5 scenarios)
manual-test-webui:
    ./scripts/manual-test-webui.sh

# Launch manual agent start script for testing agent integration
manual-test-agent-start *args:
    ./scripts/manual-test-agent-start.py {{args}}

# Launch manual agent record script for testing recording functionality
manual-test-ah-agent-record *args:
    ./scripts/manual-test-agent-start.py --record {{args}}

# Run manual task workflow (interactive + non-interactive variants)
manual-test-task:
    ./scripts/manual-test-task.sh

# Launch manual TUI test script for testing TUI functionality
# Usage: just manual-test-tui [--repo NAME] [--fs TYPE]
#   --repo NAME: Repository name to create (default: example-repo)
#   --fs TYPE: Filesystem type - zfs, btrfs, apfs, or tmp (default: zfs)
manual-test-tui *args:
    ./scripts/manual-test-tui.py {{args}}

# Launch remote-mode TUI manual testing workflow (REST or mock server)
manual-test-tui-remote *args:
    ./scripts/manual-test-remote.py {{args}}

# Convenience wrapper for mock server remote testing (loads default scenario)
manual-test-tui-remote-mock *args:
    ./scripts/manual-test-remote.py --mode mock {{args}}

# Automated smoke test used by CI to validate remote manual-test harness
test-manual-remote-smoke:
    ./scripts/manual-test-remote.py --mode mock --smoke

# Run WebUI scenario tests (with Rust mock-server)
webui-test-scenario:
    cd webui/app && yarn test:run src/test/__tests__/

# Run all WebUI E2E tests with Playwright.
#
# The `webui-build-mock` dependency is load-bearing, not belt-and-braces.
# start-servers.sh only checks that the backend binaries EXIST (it errors with
# "is missing. Build it first"); it has no way to tell a stale binary from a
# fresh one, so without this dependency the suite silently exercises whatever
# happens to be sitting in CARGO_TARGET_DIR/debug. That can be arbitrarily old,
# which makes every result unsound in the worst way: a server-side fix appears
# not to work, and a server-side regression appears not to exist.
#
# Observed 2026-09-13: a portal fix committed at 04:57 was tested against an
# `ah-admin-api.exe` built at 04:50, so the run reproduced the exact bug the
# fix removes. `webui-test` already declared these deps; the e2e/perf/display
# variants did not, despite launching the same servers.
webui-test-e2e: webui-build-libs webui-build-mock
    cd webui/e2e-tests && {{rq-webui}} ./start-servers.sh

# Run WebUI accessibility tests only
webui-test-a11y:
    cd webui/app && yarn test:run src/test/__tests__/accessibility.test.tsx

# Run WebUI performance tests only
webui-test-perf: webui-build-libs webui-build-mock
    cd webui/e2e-tests && {{rq-webui}} ./start-servers.sh tests/performance-tests.spec.ts

# Run all WebUI test suites (unit, scenario, Storybook stories, E2E).
# a11y and perf are NOT included — run `just webui-test-a11y` /
# `just webui-test-perf` separately.
webui-test-all: webui-test-unit webui-test-scenario webui-test-storybook webui-test-e2e

# Run WebUI E2E tests in headed mode (visible browser)
webui-test-headed:
    yarn workspace ah-webui-e2e-tests run test:headed

# Run WebUI E2E tests in debug mode
webui-test-debug:
    yarn workspace ah-webui-e2e-tests run test:debug

# Run WebUI E2E tests in UI mode
webui-test-ui:
    yarn workspace ah-webui-e2e-tests run test:ui

# Show WebUI test reports
webui-test-report:
    yarn workspace ah-webui-e2e-tests run report

# Show failed WebUI tests from the most recent run
webui-test-failed:
    ./scripts/webui-test-failed.sh

# Run Storybook component tests using @storybook/test-runner
# Starts a Storybook dev server in the background, runs the test-runner against it,
# and cleans up the server process on exit.
# Each story file is transformed into a test case run in a headless Playwright browser.
# Usage: just webui-test-storybook              # Run all story tests
#        just webui-test-storybook --junit      # Generate JUnit XML output for CI
[positional-arguments]
webui-test-storybook *args: webui-build-libs
    ./scripts/webui-test-storybook.sh "$@"

# The UI kit (specs/Design-System/UI-Kit.md): write its two builds from
# assets/ui-kit/ah-ui-kit.css and app.css (commit them), or check they are current.
ui-kit-build:
    cd webui/app && npx tsx scripts/build-ui-kit.ts

ui-kit-build-check:
    cd webui/app && npx tsx scripts/build-ui-kit.ts --check

# The UI kit's guards that need no browser (bridge, drift, tokens, contrast,
# chart; the Extension Page Kit's layer and the plugin host's tui-kit and
# runtime charts).
test-ui-kit:
    cd webui/app && npx vitest run --config vitest.ui-kit.config.ts
    cd js-libs/plugin-host && ../../node_modules/.bin/vitest run tests/tui-kit.test.ts tests/client-runtime-charts.test.ts tests/client-runtime.test.ts

# The UI kit's browser checks against a Storybook it starts (no leak; the
# catalog in every theme; live theme switches). Captures and the log go to
# target/ui-kit-visual/<timestamp>/. Arguments go to the check, e.g.
# `just test-ui-kit-visual --checks extension` (the Extension Page Kit's only).
[positional-arguments]
test-ui-kit-visual *args:
    ./scripts/test-ui-kit-visual.sh "$@"

# WebUI include patterns as a multiline string
REPOMIX_WEBUI_PATTERNS := replace("""
specs/WebUI-PRD.md
milestones/WebUI-E2E-Testing.plan.org
docs/archive/milestone-status/WebUI.md
specs/REST-Service.md
specs/REST-Service.status.md
specs/Configuration.md
specs/Agent-Workflow-GUI.md
specs/Schemas/session-events.schema.json
webui/**
""", "\n", ",")

# Create repomix bundle of all WebUI-related files (specs + implementation)
repomix-webui *args:
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-WebUI.md \
        --style markdown \
        --header-text "WebUI Complete Implementation and Specification" \
        --include "{{REPOMIX_WEBUI_PATTERNS}}" \
        {{args}}

# Create repomix bundle of all specs files
repomix-specs *args:
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix specs/ -o {{REPOMIX_OUT_DIR}}/Agent-Harbor-Specs.md --style markdown --header-text "Agent Harbor Specifications" {{args}}

# Create repomix bundle of all 3rd-Party-Agents files
repomix-agent-questions *args:
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        specs/3rd-Party-Agents/ \
        --output {{REPOMIX_OUT_DIR}}/Agent-Questions.md \
        --style markdown \
        --header-text "Third-Party Agent Integration Questions and Research" \
        {{args}}

# Create repomix bundle of Multi-OS fleet specs and related status/plans
REPOMIX_MULTI_OS_FLEET_PATTERNS := replace("""
specs/Multi-OS-Testing.md
milestones/Fleet-Connect.milestones.org
docs/archive/milestone-status/Multi-OS-Testing.md
specs/FS-Snapshots/FS-Snapshots-Overview.md
specs/Agent-Time-Travel.md
specs/Lima-VM-Images.md
specs/Lima-VM-Images.status.md
specs/Executor-Enrollment.md
specs/CLI.md
specs/Repository-Layout.md
specs/Logging-Guidelines.md
specs/Configuration.md
docs/research/How-to-persistent-SSH-connections.md
docs/research/Intro-to-Mutagen-Projects.md
docs/research/Can-SSH-work-over-HTTPS.md
""", "\n", ",")

repomix-multi-os-fleets *args:
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-Multi-OS-Fleets.md \
        --style markdown \
        --header-text "Multi-OS Fleets Specifications and Plans" \
        --include "{{REPOMIX_MULTI_OS_FLEET_PATTERNS}}" \
        {{args}}

# Use browsers supplied by Nix when present; otherwise install Playwright's
# browser bundle for local non-Nix development.
webui-install-browsers:
    if [ -n "${PLAYWRIGHT_BROWSERS_PATH:-}" ] && { [ "${PLAYWRIGHT_BROWSERS_PATH#/nix/store/}" != "$PLAYWRIGHT_BROWSERS_PATH" ] || { [ -d "$PLAYWRIGHT_BROWSERS_PATH" ] && [ ! -w "$PLAYWRIGHT_BROWSERS_PATH" ]; } || find "$PLAYWRIGHT_BROWSERS_PATH" -mindepth 1 -maxdepth 1 -name 'chromium-*' -print -quit 2>/dev/null | grep -q .; }; then \
        echo "Using configured Playwright browsers from $PLAYWRIGHT_BROWSERS_PATH"; \
    else \
        yarn workspace ah-webui-e2e-tests run install-browsers; \
    fi

# Run all WebUI checks (lint, type-check, build, test)
webui-check:
    just webui-knip
    just webui-type-check
    just webui-lint
    just webui-type-coverage
    just webui-build
    just webui-build-ssr
    just webui-build-mock
    just webui-test

# Electron GUI Development Targets
# ================================

# Install dependencies for Electron GUI
electron-install:
    yarn workspace agent-harbor-gui install

# Generate every app-icon asset (Electron, Linux sizes, favicons) from the
# master in scripts/app_icon/master.json (BSG-AREQ1 in Brand-Style-Guide.md).
electron-generate-icons:
    cd "{{root-dir}}" && python3 -m scripts.app_icon.generate

# Build Node.js mock server for Electron integration tests
# The electron test fixture spawns this server for mock mode testing
electron-build-mock-server:
    yarn workspace ah-webui-mock-server run build

# Ensure the commercial platform submodule is present for WebUI routes that
# import @agent-harbor/platform viewmodels.
init-platform-submodule:
    @bash scripts/init-platform-submodule.sh

# Build WebUI in static mode and copy to Electron resources
#
# Concurrency: build-csr.sh takes the checkout-scoped WebUI build lock itself.
# It swaps tracked sources in place and drives "vinxi build", which recursively
# deletes .vinxi/build/<router>; a concurrent "vinxi dev" (from
# "just webui-test-e2e") would otherwise wipe the bundle out from under this
# recipe. Every step below therefore reads the stable snapshot that build-csr.sh
# publishes under webui/app/dist/webui-build/, never .vinxi/build directly.
# See scripts/webui-build-lock.sh.
electron-build-webui: init-platform-submodule
    @echo "Building WebUI in CSR mode for Electron (via build-csr.sh)..."
    cd webui/app && bash scripts/build-csr.sh
    @echo "Copying WebUI client bundle to Electron resources..."
    rm -rf electron-app/resources/webui-static
    mkdir -p electron-app/resources/webui-static
    cp -r webui/app/dist/webui-build/_build electron-app/resources/webui-static/
    @echo "Generating index.html with correct asset hashes..."
    ./scripts/generate-electron-index.sh
    @echo "Preparing WebUI assets for Rust binary embedding..."
    rm -rf webui/app/dist/client/_build && mkdir -p webui/app/dist/client/_build
    cp -r webui/app/dist/webui-build/_build/* webui/app/dist/client/_build/ && cp -r webui/app/dist/webui-build/_build/.vite webui/app/dist/client/_build/
    ./scripts/generate-embedded-webui-index.sh
    @echo "WebUI client bundle ready for Electron"

# Run Electron GUI in development mode (with hot reload)
# Note: This expects a WebUI server running on localhost:3001
# Use 'just electron-manual-test' for a full automated setup
electron-dev:
    @echo "⚠️  Make sure a WebUI server is running on http://localhost:3001"
    @echo "   You can start one with: just webui-mock-server"
    @echo ""
    yarn workspace agent-harbor-gui run dev

# Build Electron GUI for production (includes WebUI static build and native addon)
electron-build: electron-build-webui
    yarn workspace agent-harbor-gui run build

# Build Electron GUI for development (no native addon, no WebUI build)
electron-build-dev:
    yarn workspace agent-harbor-gui run build:dev

# Lint Electron GUI code
electron-lint:
    yarn workspace agent-harbor-gui run lint

# Format Electron GUI code
electron-format:
    yarn workspace agent-harbor-gui run format

# Type check Electron GUI code
electron-type-check:
    yarn workspace agent-harbor-gui run type-check

# Capture Electron app screenshots for visual design review
electron-screenshot-stories *args:
    cd electron-app && npx tsx scripts/capture-screenshots.ts {{args}}

# Test Electron GUI with Playwright
electron-test: electron-build-webui electron-build-mock-server
    @echo "Building Electron app for testing..."
    yarn workspace agent-harbor-gui run build:dev
    @echo "Running Playwright tests..."
    yarn workspace agent-harbor-gui run test --project=unit --project=electron

# Test Electron GUI with Playwright (headed mode for debugging)
electron-test-headed: electron-build-webui electron-build-mock-server
    @echo "Building Electron app for testing..."
    yarn workspace agent-harbor-gui run build:dev
    @echo "Running Playwright tests in headed mode..."
    yarn workspace agent-harbor-gui run test:headed

# Test Electron GUI unit tests only (fast, no WebUI build needed)
# This runs adapter tests, RPC tests, and other unit tests without launching Electron
electron-test-unit:
    @echo "Building Electron app for unit testing..."
    yarn workspace agent-harbor-gui run build:dev
    @echo "Running unit tests..."
    yarn workspace agent-harbor-gui run test --project=unit

# Test Electron GUI integration tests only (requires WebUI mock server)
# This launches the full Electron app with a mock WebUI server
electron-test-integration: electron-build-webui electron-build-mock-server
    @echo "Building Electron app for integration testing..."
    yarn workspace agent-harbor-gui run build:dev
    @echo "Running integration tests (Electron + mock server)..."
    yarn workspace agent-harbor-gui run test --project=electron

# Run Electron integration tests with mock server (fast, for development)
# Uses ELECTRON_TEST_MODE=mock which starts the Node.js mock server
electron-test-mock: electron-build-webui electron-build-mock-server
    @echo "Building Electron app for mock mode testing..."
    yarn workspace agent-harbor-gui run build:dev
    @echo "Running integration tests (Electron + mock server)..."
    ELECTRON_TEST_MODE=mock yarn workspace agent-harbor-gui run test --project=electron-mock

# Run Electron integration tests with bundled ah binary (production-like)
# This tests the actual app bundle layout where Electron spawns ah webui
electron-test-production: webui-build-csr
    @echo "Building ah CLI with embedded webui assets..."
    @# Force recompilation of ah-rest-server to pick up new CSR assets
    @# (rust-embed embeds at compile time, but Cargo doesn't track these files)
    touch crates/ah-rest-server/src/webui_assets.rs
    cargo build -p ah-cli --release
    @echo "Building Electron app for production mode testing..."
    yarn workspace agent-harbor-gui run build:dev
    @echo "Copying and signing CLI binary to simulate app bundle..."
    cd electron-app && ./scripts/copy-cli-binary.sh release
    @# Ad-hoc sign the binary (required on macOS to prevent SIGKILL when spawned from Electron)
    codesign -s - electron-app/dist-electron/cli/ah-* || true
    @echo "Running integration tests (Electron + bundled ah binary)..."
    ELECTRON_TEST_MODE=production yarn workspace agent-harbor-gui playwright test --project=electron-production

# Run all Electron GUI tests (unit + integration)
# Use this in CI or for complete test coverage
electron-test-all: electron-build-webui electron-build-mock-server
    @echo "Building Electron app for testing..."
    yarn workspace agent-harbor-gui run build:dev
    @echo "Running all Electron tests (unit + integration)..."
    yarn workspace agent-harbor-gui playwright test --project=unit --project=electron

# Test Electron GUI in headless X11 (Xvfb)
# Wraps the full electron test suite in a virtual framebuffer for headless environments
# Usage: just electron-test-xvfb                    # Run tests in headless X11
#        just electron-test-xvfb --record           # Run tests with video recording
[positional-arguments]
electron-test-xvfb *args: electron-build-webui electron-build-mock-server
    @echo "Building Electron app for testing..."
    yarn workspace agent-harbor-gui run build:dev
    @echo "Running Playwright tests in Xvfb..."
    ./scripts/xvfb-run-test.sh "$@" yarn workspace agent-harbor-gui playwright test --project=unit --project=electron

# Run Electron integration tests in CI (assumes builds are already done)
# This is called from within xvfb-run-test.sh in the CI workflow
electron-test-integration-ci:
    @echo "Running Electron integration tests (CI mode)..."
    @# Playwright test fixtures start the Node.js mock server automatically on port 3001
    yarn workspace agent-harbor-gui playwright test --project=electron

# Smoke test: verify `ah webui` serves embedded webui assets correctly
# Builds CSR static files, compiles them into the ah binary via rust-embed,
# then launches `ah webui` (without AH_WEBUI_DIR) and checks HTTP responses.
# This catches bugs where packaged apps fail to serve the webui.
test-webui-embedded-assets: webui-build-csr
    @echo "Building ah CLI with embedded webui assets (debug)..."
    @# Force recompilation so rust-embed picks up the new CSR files
    touch crates/ah-rest-server/src/webui_assets.rs
    cargo build -p ah-cli
    @echo "Running embedded assets smoke test..."
    ./scripts/test-webui-embedded-assets.sh

# Same as test-webui-embedded-assets but uses a release build
test-webui-embedded-assets-release: webui-build-csr
    @echo "Building ah CLI with embedded webui assets (release)..."
    touch crates/ah-rest-server/src/webui_assets.rs
    cargo build -p ah-cli --release
    @echo "Running embedded assets smoke test..."
    AH_BINARY={{target_dir}}/release/ah ./scripts/test-webui-embedded-assets.sh

# Validate the explicit, WebUI-only Cloudflare Pages production dispatch.
test-production-webui-deploy-workflow:
    @"{{root-dir}}/tests/production-webui-deploy-workflow-test"

# Validate least-privilege Attic reads and the two explicit Nix CI publishers.
test-attic-workflow-contract:
    @"{{root-dir}}/tests/attic-workflow-contract-test"

# Validate that the Linux package verifier rejects symlinks into /nix/store.
test-package-store-symlinks:
    @"{{root-dir}}/tests/package-store-symlink-test"

# Validate that the portable Linux tarball carries the polkit policy, oq,
# ah-mcp-connector and llm-api-proxy, and that verify-portable-linux-tarballs
# rejects one without.
test-portable-linux-tarball-contents:
    @"{{root-dir}}/tests/portable-linux-tarball-contents-test"

# Validate the Windows WebUI release check's launch, fail-fast and diagnostics.
test-assert-webui-ps1:
    @"{{root-dir}}/tests/assert-webui-ps1-test"

# Validate the Linux/macOS WebUI release check's timing, fail-fast and diagnostics.
test-assert-webui-sh:
    @"{{root-dir}}/tests/assert-webui-sh-test"

# Validate that the release dev shell carries the package verifier's extractors.
test-release-shell-tools:
    @"{{root-dir}}/tests/release-shell-tools-test"

# Validate that collecting the Windows installers needs nothing beyond pwsh.
test-collect-windows-artifacts:
    @"{{root-dir}}/tests/collect-windows-artifacts-test"

# Validate that the MSI's msiProjectCreated hook adds the CLI directory to the
# user Path and keeps the WinFsp check (IS-M11, WQ8). Needs node (dev shell).
test-msi-user-path-hook:
    @python3 "{{root-dir}}/tests/msi_user_path_hook_test.py"

# Validate that collecting the Electron Linux packages takes exactly each
# architecture's AppImage, deb and rpm (electron-builder's x64 AppImage name
# carries no architecture), and that the release verify job requires them.
test-collect-electron-artifacts:
    @python3 "{{root-dir}}/tests/collect_electron_artifacts_test.py"

# Refuse a repository input that is not one package file per format, name,
# version and architecture, or that holds a package no packaging/nfpm/*.yaml
# declares (PKG-AREQ10, BPP-M2p). release.yml's build-and-upload-repos runs it
# after check-repo-package-versions.sh, before any repository is built.
check-repo-package-names dir="dist/packages":
    python3 -I "{{root-dir}}/scripts/check-repo-package-names.py" "{{dir}}"

# Validate the package-name guard against real nFPM packages in all four
# formats and decoys of electron-builder's agent-harbor-gui_* files (BPP-M2p).
test-release-repo-package-names:
    @python3 "{{root-dir}}/tests/release_repo_package_names_test.py"

# Validate that Nix bundler packages never reach the APT/YUM input and that a
# repository is only built from the release's own package files.
test-release-linux-repo-packages:
    @"{{root-dir}}/tests/release-linux-repo-packages-test"

# Validate that the YUM repository signs every .rpm with the release key and
# refuses one that is unsigned or signed with another key (specs/Packaging.md,
# "RPM package signatures"), and that the APT and YUM repositories sign only
# with a key in the trusted keys directory, serve its keyring and verify
# against it ("The release key and its keyring package"). Throwaway keys; real
# nFPM, rpmsign, createrepo_c, reprepro and gpgv.
test-yum-repo-rpm-signing:
    @"{{root-dir}}/tests/yum-repo-rpm-signing-test"

# Validate scripts/build-signed-linux-repos.sh: it signs only with a key
# packaging/keys names, says which key it expected and found, and leaves no key
# on the runner. Throwaway keys; the real signing programs.
test-build-signed-linux-repos:
    @"{{root-dir}}/tests/build-signed-linux-repos-test"

# Validate scripts/archive_keyring.py: packaging/keys holds the sealed release
# key alone, named by its fingerprint, and the keyrings and the pinned list
# built from it agree with gpg and gpgv (specs/Packaging.md § "The release key
# and its keyring package"). Throwaway keys.
test-archive-keyring:
    @python3 -I "{{root-dir}}/tests/archive_keyring_test.py"

# The install script on debian:12, ubuntu:22.04, ubuntu:24.04, rockylinux:9
# and fedora:41 installs from APT and YUM test repositories signed with a
# throwaway key it pins, and verifies them through the keyring package's file;
# it refuses a served keyring with a key outside its pinned list. Opt-in:
# needs docker and network (stand-in payloads, real packages and scripts).
test-install-script-signed-repos:
    @"{{root-dir}}/tests/install-script-signed-repos-test"

# Validate that the release bundles only agent-harbor-fs with the Nix bundler
# and that its 2 GiB asset guard fails instead of moving a file (BPP-M2n).
test-nix-bundler-release-outputs:
    @python3 -I "{{root-dir}}/tests/nix_bundler_release_outputs_test.py"

# Validate that the retired Linux AppImage activation channel has no launcher,
# proof, recipe, bundler or gate family left (BPP-M2n).
test-appimage-activation-channel-retired:
    @python3 -I "{{root-dir}}/tests/appimage_activation_channel_retired_test.py"

# Validate scripts/pin_staging_check.py (the staging-hub check before a
# proxy-only pin from agents) against a loopback stub hub: each row's verdict,
# that the token is only ever the Authorization header, synthetic ids only.
test-pin-staging-check:
    @python3 -I "{{root-dir}}/tests/pin_staging_check_test.py"

# The Windows install script, install/install.ps1 (IS-M11): Pester 5 under pwsh
# on Linux, with the Windows-only commands mocked behind the script's seams.
# Needs the dev shell (pwsh, and AH_PESTER_MODULE from nix/pester.nix).
test-install-script-windows-unit:
    @pwsh -NoProfile -NonInteractive -File "{{root-dir}}/tests/install-script-windows/run-tests.ps1"

# /windows of the bundle is the PowerShell script (IS-M11): the bundler's
# install.ps1 and _redirects, or, with --base-url URL [--dist DIR], a live
# deployment. Needs pwsh (the dev shell).
#   just test-install-script-windows-served
#   just test-install-script-windows-served --base-url https://install.agent-harbor.com
test-install-script-windows-served *ARGS:
    @python3 -I "{{root-dir}}/tests/install_script_windows_served_test.py" {{ARGS}}

# The release's Windows signing gate and the channel 3 upload of the signed
# MSIs (IS-M11): scripts/windows-signing-gate.sh and
# scripts/upload-windows-cloudflare.sh, with a fake rclone. No network.
test-windows-release-publishing:
    @"{{root-dir}}/tests/windows-release-publishing-test"

# The channel 3 upload of the Linux portable tarballs and their signed
# SHA256SUMS (specs/Packaging.md § Linux portable tarball authentication),
# with a fake rclone and a throwaway gpg key. No network.
test-linux-portable-release-publishing:
    @python3 -I "{{root-dir}}/tests/linux_portable_release_publishing_test.py"

# The Windows updater's build and publication (BPP-M2u): the publication rule
# of the channel 3 upload against a local rclone tree, the osslsigncode
# signature check, the probe's Windows checks (--prefix), and the contracts of
# the feed, the WiX package guard, the UpgradeCode and the release jobs. Needs
# the dev shell (rclone, osslsigncode, openssl, node).
test-windows-updates:
    @"{{root-dir}}/tests/windows_update_publish_test"
    @"{{root-dir}}/tests/verify_windows_msi_authenticode_test"
    @"{{root-dir}}/tests/check-public-channels-windows-test"
    @python3 "{{root-dir}}/tests/windows_update_contract_test.py"

# windows_update_verdict_parity (BPP-M2u): install.ps1 and ah-update-helper
# give the same verdicts on one fixture set. On Linux the SHA256SUMS, version
# and signature-fact cases run; on Windows the real signed-file cases too.
# Needs Pester 5 (AH_PESTER_MODULE, the dev shell) and cargo.
test-windows-update-verdict-parity:
    cargo build -p ah-windows-updater --bin ah-update-helper
    AH_UPDATE_HELPER="${CARGO_TARGET_DIR:-{{root-dir}}/target}/debug/ah-update-helper$(if [ "$(uname -o 2>/dev/null)" = Msys ]; then echo .exe; fi)" pwsh -NoProfile -NonInteractive -Command "Import-Module -Name \$env:AH_PESTER_MODULE -MinimumVersion 5.7.1 -Force; \$c = New-PesterConfiguration; \$c.Run.Path = '{{root-dir}}/tests/install-script-windows/UpdateVerdictParity.Tests.ps1'; \$c.Run.Exit = \$true; Invoke-Pester -Configuration \$c"

# Windows binaries are signed inside electron-builder (MSI4 (a)): the hook and
# its wiring in electron-builder.yml and release.yml, its argument handling,
# and the check that the update metadata hashes the signed installers. No
# Windows host: signing itself is proved by the release job's checks.
test-windows-signing:
    @python3 "{{root-dir}}/tests/windows_signing_contract_test.py"
    @python3 "{{root-dir}}/tests/check_windows_update_metadata_test.py"
    @node --test "{{root-dir}}/tests/custom_sign_hook_test.cjs"

# Validate that the install script refuses an Intel Mac and requests the arm64 DMG on Apple Silicon.
test-install-script-intel-macos:
    @"{{root-dir}}/tests/install-script-intel-macos-test"

# The served install script runs under dash, busybox sh and bash (`curl | sh`),
# and installs bash on Alpine when it is missing. Needs the dev shell (dash, busybox).
test-install-script-posix-entry:
    @"{{root-dir}}/tests/install-script-posix-entry-test"

# The bundle's dispatcher, usage and options are install/install.sh's own.
test-install-script-one-dispatcher:
    @"{{root-dir}}/tests/install-script-one-dispatcher-test"

# CI and the recipes run the served installer; scripts/install.sh is retired.
test-install-script-ci-contract:
    @"{{root-dir}}/tests/install-script-ci-contract-test"

# The distribution test runs nightly and on release dry runs, not on every PR
# (operator decision H2 (a), 2026-11-25).
test-install-script-distro-schedule-contract:
    @python3 "{{root-dir}}/tests/install_script_distro_schedule_contract.py"

# The native route: derivative distributions, prerequisites, repository lines,
# refusals, --dry-run and per-variant verification, on faked hosts.
test-install-script-native-routes:
    @"{{root-dir}}/tests/install-script-native-routes-test"

# Which route each host takes: derivatives by ID, ID_LIKE and PATH, dnf or yum,
# openSUSE/SLES refused, NixOS the module, non-x86_64 Linux refused (IS-M3).
test-install-script-distro-detection:
    @"{{root-dir}}/tests/install-script-distro-detection-test"

# Re-running the installer: an installed variant is offered the upgrade
# ([y/N]), left as it is on n or without a terminal, upgraded with --yes (IS-M3).
test-install-script-rerun:
    @"{{root-dir}}/tests/install-script-rerun-test"

# Per-variant verification, --version refused on Linux before any command and
# honoured on macOS (IS-M3).
test-install-script-verify:
    @"{{root-dir}}/tests/install-script-verify-test"

# The Arch repository publishes agent-harbor.db and .files as regular files,
# and the channel probe reads x86_64/agent-harbor.db (IS-M3). Needs repo-add
# (the dev shell's pacman).
test-arch-repo-files:
    @python3 -I "{{root-dir}}/tests/arch_repo_files_test.py"

# The Nix route is retired (IS-M2): NixOS gets the agent-harbor/nixpkgs
# module's configuration and nothing installed, --nix and its options are
# refused with exit 2, and a host with Nix takes the native route.
test-install-script-nix-route:
    @"{{root-dir}}/tests/install-script-nix-route-test"

# The release and nix-ci publish the install script without Nix store paths,
# and test-distro runs the distro harness (IS-M2). No network, no containers.
test-install-script-release-contract:
    @"{{root-dir}}/tests/install-script-release-contract-test"

# README.md, llms.txt, llms-full.txt, every public site under apps/ and docs/
# name only install routes that exist: no github:agent-harbor/agent-harbor
# flake, get.agent-harbor.com/sh, Cachix, install-nix.sh, old Homebrew taps,
# Scoop, Winget or the irm line (IS-M8). Reads the tree.
test-public-pages-stale-routes:
    @python3 -I "{{root-dir}}/tests/public_pages_stale_routes_test.py"

# The APT and DNF steps of the public pages use the key files that the package
# repositories serve and the keys of packaging/keys/. Reads the tree.
test-published-key-routes:
    @python3 -I "{{root-dir}}/tests/published_key_routes_test.py"

# The end-user Docker image is discontinued: no release job builds or pushes
# it, no Nix output or recipe builds it, the installer does not offer it,
# packaging/docker/ is gone and the Helm chart is marked deprecated. Reads the
# tree.
test-end-user-docker-image-discontinued:
    @python3 -I "{{root-dir}}/tests/end_user_docker_image_discontinued_test.py"

# The distro harness's own logic (matrix, docker invocation, outcome
# judgement) with a fake docker. No containers.
test-install-script-distro-harness:
    @"{{root-dir}}/tests/install-script-distro-test/harness-test"

# This branch's bundle piped into each distribution container's own sh
# (--yes: it installs agent-harbor) against the production repositories, with
# the outcome tests/install-script-distro-test/distro-test.sh expects per
# distribution (nix-ci test-distro runs one distribution per job). Needs docker.
#   just test-install-script-distro                 # every distribution
#   just test-install-script-distro debian:12       # one
test-install-script-distro +DISTROS="all":
    "{{root-dir}}/tests/install-script-distro-test/distro-test.sh" run {{DISTROS}}

# The same with --dry-run: each container shows its route and plan and
# nothing is installed, even in the container. Needs docker.
test-install-script-distro-dry-run +DISTROS="all":
    "{{root-dir}}/tests/install-script-distro-test/distro-test.sh" run --dry-run {{DISTROS}}

# Validate that the Homebrew cask is staged for Apple Silicon from the arm64 DMG alone.
test-stage-homebrew-cask:
    @"{{root-dir}}/tests/stage-homebrew-tap-release-assets-test"

# Validate Windows CLI staging, including a relocated Cargo target directory.
test-stage-windows-cli:
    @python3 "{{root-dir}}/tests/stage_windows_cli_test.py"

# Validate the Windows onnxruntime.dll provisioning from the pinned NuGet
# package (crafted packages over file:// URLs; no network).
test-provision-onnxruntime-windows:
    @python3 -I "{{root-dir}}/tests/provision_onnxruntime_windows_test.py"

# Validate that the bundled oq is built from Cargo.lock's org-query pin.
test-build-oq-from-cargo-lock:
    @python3 "{{root-dir}}/tests/build_oq_from_cargo_lock_test.py"

# Validate that the apk and Arch packages conflict with the unrelated `oq`
# package, and the deb and rpm do not (real nfpm packages).
test-nfpm-oq-conflict:
    @python3 "{{root-dir}}/tests/nfpm_oq_conflict_test.py"

# Validate that the .apk of agent-harbor, and no other package, installs the snapshot daemon's OpenRC service, and that the
# maintainer scripts give the OpenRC steps (real nfpm packages, IS-M6).
# AH_OPENRC_CONTAINER_TEST=1 also loads the script with openrc-run in an
# alpine container (needs docker).
test-nfpm-openrc-service:
    @python3 "{{root-dir}}/tests/nfpm_openrc_service_test.py"

# Validate that every nFPM package with an install hook runs the same hook on
# a pacman or apk upgrade (Arch post_upgrade(), apk .post-upgrade; IS-M9 G2).
# AH_NFPM_UPGRADE_CONTAINER_TEST=1 also upgrades agent-harbor and its
# components with the real pacman and apk in containers (needs docker).
test-nfpm-upgrade-hooks:
    @python3 "{{root-dir}}/tests/nfpm_upgrade_hooks_test.py"

# Validate that the CLI-only Homebrew formula is retired: only the cask is
# packaged and staged, and nothing maintains a formula (BPP-M2p).
test-homebrew-formula-retired:
    @python3 "{{root-dir}}/tests/homebrew_formula_retired_test.py"

# Validate that the .deb, .rpm, .apk and Arch package of each nFPM config
# install the same files with the same modes, and the same /usr/bin
# launchers with their payloads (IS-M9 G3; real nfpm packages).
test-nfpm-format-parity:
    @python3 "{{root-dir}}/tests/nfpm_format_parity_test.py"

# Validate the nFPM packages' relations and dependency tiers: three packages,
# no shared path, the components at agent-harbor's own version, the Electron
# libraries hard and the desktop stack soft (hard on Arch) (BPP-M2p).
# AH_NFPM_RELATIONS_CONTAINER_TEST=1 also upgrades an earlier agent-harbor with
# the real apt, dnf, pacman and apk in containers (needs docker).
test-nfpm-package-relations:
    @python3 "{{root-dir}}/tests/nfpm_package_relations_test.py"

# Validate the agent-harbor package's desktop integration (BPP-M2p): icons,
# /usr/bin/agent-harbor-gui, the desktop entry, the AppArmor profile and the
# RPM %posttrans in all four formats; with AH_NFPM_DESKTOP_CONTAINER_TEST=1,
# real apt and dnf installs (chrome-sandbox mode, the stale electron-builder
# profile, the launcher across an upgrade from electron-builder's package).
test-nfpm-desktop-integration:
    @python3 "{{root-dir}}/tests/nfpm_desktop_integration_test.py"

# scripts/stage-nfpm-electron-tree.sh, which makes the app's copies of the CLI
# links to the nFPM payload's bin/ (BPP-M2p size follow-up). No packaging tools.
test-stage-nfpm-electron-tree:
    @python3 "{{root-dir}}/tests/stage_nfpm_electron_tree_test.py"

# The nFPM agent-harbor app starts under its AppArmor profile in an Ubuntu
# 24.04 Incus VM with kernel.apparmor_restrict_unprivileged_userns=1, and does
# not without it (BPP-M2p). Needs Incus with KVM and the three .deb files of a
# build that carries the real Electron app in `dir`; creates and deletes its VM.
test-nfpm-apparmor-userns-incus dir:
    @AH_NFPM_APPARMOR_INCUS_TEST=1 AH_NFPM_APPARMOR_INCUS_PACKAGES="{{dir}}" python3 "{{root-dir}}/tests/nfpm_apparmor_userns_incus_test.py"

# Install agent-harbor without recommended packages in debian:12 and
# fedora:41 and check that ah works without the desktop stack and names what
# browser automation is missing: sway, then a deleted Electron library
# (BPP-M2p). Opt-in: needs docker, network, a built ah and an Electron runtime;
# see the test's header (AH_HEADLESS_AH_BIN, AH_HEADLESS_ELECTRON_DIR).
test-native-linux-package-headless:
    @AH_NATIVE_LINUX_HEADLESS_TEST=1 python3 "{{root-dir}}/tests/native-linux-package-headless/headless_test.py" -v

# Validate that every published ah (the nFPM packages' and the portable and
# musl tarballs') follows AH_BUILD_CHANNEL, that release.yml builds them
# before the WebUI embed and checks each tarball's channel (IS-M9; no Nix
# build), and that every Linux portable tarball job checks its ah serves
# the embedded WebUI.
test-lightweight-packages-release-channel:
    @python3 "{{root-dir}}/tests/lightweight_packages_release_channel_test.py"

# Refuse the nFPM packages in <dist> unless each is there in all four formats
# with identical files, no path is in two packages, agent-harbor carries the
# Electron app and puts ah and oq on PATH, pacman and apk upgrades run the activation, and (with
# --ah-channel=<channel>) the ah payload reports that build channel. release.yml
# runs it on the packages it built (IS-M9).
[positional-arguments]
check-nfpm-packages dist="dist" *options:
    python3 -I "{{root-dir}}/scripts/check_nfpm_packages.py" "${@:2}" "$1"

# Refuse each Linux tarball (portable or musl static) whose bin/ah does not
# report the given build channel in `ah --version`. release.yml runs it on the
# tarballs of the runner's own architecture before they are uploaded.
[positional-arguments]
check-tarball-ah-channel channel +tarballs:
    python3 -I "{{root-dir}}/scripts/check_tarball_ah_channel.py" --channel "$1" "${@:2}"

# Refuse each artifact (a built `ah`, or a directory such as the WebUI bundle)
# that names a machine of the internal fleet; the names are listed once, in
# scripts/release-fleet-names.txt. release.yml runs it on every `ah` a Linux
# tarball ships, before upload.
[positional-arguments]
check-release-fleet-names +paths:
    python3 -I "{{root-dir}}/scripts/check-release-fleet-names.py" "$@"

# The check above, and the release.yml steps that run it. No build needed;
# AH_FLEET_NAMES_BINARY=/path/to/ah also scans a built binary.
test-release-fleet-names:
    @python3 "{{root-dir}}/tests/release_fleet_names_test.py"

# The release check above, on real nfpm packages of the real configs, with
# each defect it exists for put into the directory (IS-M9).
test-check-nfpm-packages:
    @python3 "{{root-dir}}/tests/check_nfpm_packages_test.py"

# The packages scripts/verify-electron-linux.sh mounts into its containers are
# readable by a container user that is not the file owner, and the guests of
# it and verify-{deb,rpm,arch,alpine}-install.sh refuse a package they cannot
# read instead of passing an unexpanded glob on (dry runs 45320467851 and
# 45414257822).
test-verify-electron-linux-staging:
    @python3 -I "{{root-dir}}/tests/verify_electron_linux_staging_test.py"

# The Linux release CLI recipes build exactly the binaries the release ships
# (release dry run 45768959783: an unshipped binary failed to link on arm64).
test-release-cli-build-bins:
    @python3 -I "{{root-dir}}/tests/release_cli_build_bins_test.py"

# A commit hash is never a package version, even one made only of digits: nFPM
# rewrites such a version but not the relations that cite it (release dry run
# 46298029534: agent-harbor could not be installed).
test-package-version-hash:
    @python3 -I "{{root-dir}}/tests/package_version_hash_test.py"

# ah-cli names no Unix-only ah-server module unguarded: that breaks the Windows
# build only after hours of compiling (release dry run 45768959783).
test-ah-cli-unix-only-server-modules:
    @python3 -I "{{root-dir}}/tests/ah_cli_unix_only_server_modules_test.py"

# Validate that the Nix-bundler agent-harbor-fs .deb and .rpm link the same
# executables beside the bundler's own link, and that the whole agent-harbor
# package is refused.
test-bundle-linux-package:
    @python3 "{{root-dir}}/tests/bundle_linux_package_test.py"

# Package and import the real Playwright dependency closure with production rules.
[positional-arguments]
test-electron-playwright-package *cases:
    @node "{{root-dir}}/tests/electron_playwright_package_test.cjs" "$@"

# Build the actual custody crate for musl and run its real ancillary-message tests.
test-key-custody-musl:
    nix build .#checks.{{arch()}}-linux.key-custody-musl --no-link --print-out-paths

# Compile the sandbox crates (sandbox-fs, sandbox-cgroups, sandbox-core,
# sbx-helper) for the static musl target the release builds, and run the
# sandbox-fs and sandbox-cgroups unit tests against musl. A libc call that
# exists for glibc only fails here instead of in the release build. Linux only.
check-sandbox-musl:
    nix build .#checks.{{arch()}}-linux.sandbox-crates-musl --no-link --print-out-paths

# Run production daemon socket cleanup regressions with the pinned musl libc.
test-server-socket-cleanup-musl:
    nix build .#checks.{{arch()}}-linux.server-socket-cleanup-musl --no-link --print-out-paths

# Exercise a production Background Process binary on private X11 and D-Bus.
test-background-linux-dbus binary:
    python3 "{{root-dir}}/tests/background_linux_dbus_runtime.py" "{{binary}}"

# Exercise Linux runtime closure assembly/staging with real GTK/fontconfig ELF.
test-linux-background-package:
    @python3 "{{root-dir}}/tests/linux_background_package_test.py"

# Focused GUI resolver/lifecycle checks for the packaged Background Process.
test-background-process-gui:
    cd electron-app && yarn exec playwright test --project=unit src/main/__tests__/background-process.test.ts

# The runtime teardown test (specs/Agent-Harbor-GUI.md § "Our own AppImage
# runtime (design D)", Tests): our type2-runtime must leave no dead FUSE mount
# in 200 rounds of each kind of SIGTERM round, and the same derivation built
# without the patch must leave at least one (exit 2 when it leaves none:
# inconclusive). Runs on the host: the runtime is static, and needs /dev/fuse
# and a setuid fusermount3 (/run/wrappers/bin on NixOS).
test-appimage-runtime-teardown rounds="200":
    nix build "{{root-dir}}#appimage-toolset" --out-link "{{appimage-toolset-link}}"
    nix build "{{root-dir}}#appimage-runtime-{{arch()}}.unpatched" --out-link "{{root-dir}}/.result/appimage-runtime-unpatched"
    PATH="/run/wrappers/bin:$PATH" python3 "{{root-dir}}/tests/appimage_runtime_teardown_test.py" \
      --runtime "$(readlink -f "{{appimage-toolset-link}}")/runtimes/runtime-{{host-electron-arch}}" \
      --control-runtime "$(readlink -f "{{root-dir}}/.result/appimage-runtime-unpatched")/bin/runtime-{{arch()}}" \
      --mksquashfs "$(readlink -f "{{appimage-toolset-link}}")/mksquashfs" --rounds "{{rounds}}"

# The extract-and-run cleanup test (specs/Agent-Harbor-GUI.md § "Our own
# AppImage runtime (design D)", Tests): started with
# --appimage-extract-and-run or APPIMAGE_EXTRACT_AND_RUN=1, our type2-runtime
# must remove $TMPDIR/appimage_extracted_<md5> when its program exits (also a
# nested tree with links, and a non-zero exit), keep it with NO_CLEANUP, and
# report a removal that fails; the upstream commit without the fix must leave
# the extraction behind (exit 2 when it does not: inconclusive). Needs no FUSE.
test-appimage-runtime-extract-cleanup:
    nix build "{{root-dir}}#appimage-toolset" --out-link "{{appimage-toolset-link}}"
    nix build "{{root-dir}}#appimage-runtime-{{arch()}}.unpatched" --out-link "{{root-dir}}/.result/appimage-runtime-unpatched"
    python3 "{{root-dir}}/tests/appimage_runtime_extract_cleanup_test.py" \
      --runtime "$(readlink -f "{{appimage-toolset-link}}")/runtimes/runtime-{{host-electron-arch}}" \
      --control-runtime "$(readlink -f "{{root-dir}}/.result/appimage-runtime-unpatched")/bin/runtime-{{arch()}}" \
      --mksquashfs "$(readlink -f "{{appimage-toolset-link}}")/mksquashfs"

# The toolset check: the Nix toolset's runtimes, beforePack.cjs's refusals and
# the post-build check of the image's runtime (tests/appimage_toolset_test.py).
test-appimage-toolset:
    nix build "{{root-dir}}#appimage-toolset" --out-link "{{appimage-toolset-link}}"
    nix build "{{root-dir}}#appimage-toolset.stockAsset" --out-link "{{root-dir}}/.result/appimage-toolset-stock-asset"
    python3 "{{root-dir}}/tests/appimage_toolset_test.py" --toolset "$(readlink -f "{{appimage-toolset-link}}")" \
      --stock-asset "$(readlink -f "{{root-dir}}/.result/appimage-toolset-stock-asset")"

# Actual AppImage, isolated headless desktop/session bus and real Waybar tray host.
test-linux-appimage-background image:
    @python3 "{{root-dir}}/tests/linux_appimage_background_smoke.py" "{{image}}"

# The AppImage through its own type-2 runtime against a real systemd --user, in an
# ephemeral Incus Ubuntu container this recipe creates and deletes (FUSE and
# extract-and-run login starts; specs/Agent-Harbor-GUI.md, "Real runtime").
# The image's runtime must be our toolset's (`just build-appimage-toolset`).
# `previous`: an image of the previous build, to test the migration of its unit.
# `control-runtime`: run the negative control instead, with the image behind
# this runtime (`nix build .#appimage-runtime-x86_64.unpatched`).
test-linux-appimage-runtime-incus image previous="" control-runtime="":
    @python3 "{{root-dir}}/tests/linux_appimage_runtime_incus.py" "{{image}}" {{ if previous == "" { "" } else { "--previous-image " + quote(previous) } }} {{ if control-runtime == "" { "" } else { "--negative-control-runtime " + quote(control-runtime) } }}

# The actual portable helper registers its tray with no Nix store or host libs.
test-linux-background-runtime package:
    @python3 "{{root-dir}}/tests/linux_appimage_background_smoke.py" --helper-package "{{package}}"

# Inspect and execute the real helper payload from each built Linux installer.
[positional-arguments]
test-linux-background-artifacts package appimage deb rpm:
    @python3 "{{root-dir}}/tests/linux_background_artifacts.py" "$@"

# Validate that CI collects Nix store garbage only when the runner is short of space.
test-ci-reclaim-nix-store:
    @"{{root-dir}}/tests/ci-reclaim-nix-store-test"

# Validate the public release channel probe against recorded channel responses.
test-check-public-channels:
    @"{{root-dir}}/tests/check-public-channels-test"

# Validate the SDK transparency-log carrier's two safety properties: an empty
# log is never inferred from a failed fetch, and an unsigned tree head never
# reaches the public origin. Both are statements about what must NEVER happen,
# so no green release run demonstrates them. Runs against a fake `rclone` and a
# fake publish gate -- no credentials, no network, no writes to the live bucket.
test-publish-sdk-transparency-log:
    @"{{root-dir}}/tests/publish-sdk-transparency-log-test"

# Validate the release gate's retrying probe loop (lagging, converging,
# unreadable, bounded retries) against recorded channel responses.
test-public-channels-gate:
    @"{{root-dir}}/tests/public-channels-gate-test"

# Validate the daily check's issue handling (open, no-op, update, close, no
# duplicates, gh failures) against a recording fake `gh`.
test-sync-public-channels-issue:
    @"{{root-dir}}/tests/sync-public-channels-issue-test"

# Validate the structure of the release gate job, the reusable gate workflow
# and the daily check workflow (needs, timeout, concurrency, if, permissions).
test-public-channels-workflow-contract:
    @bash "{{root-dir}}/tests/public-channels-workflow-contract-test"

# Validate the nixpkgs fork package bump: the edit of the real package.nix
# (idempotent, fails on an unexpected shape) and the pull-request driver
# (hashes of the published tarballs, checks awaited, merge) against a fake `gh`.
test-bump-nixpkgs-package:
    @"{{root-dir}}/tests/bump-nixpkgs-package-test"

# Pin the safety properties of the one-shot aarch64-darwin verification
# workflow for the nixpkgs fork package (read-only, no secrets, own runners,
# timeout, platform and version checks).
test-verify-fork-package-darwin-contract:
    @bash "{{root-dir}}/tests/verify-fork-package-darwin-contract-test"

# Evaluate every package the aarch64 portable release job builds, and pin each
# musl package's Rust target to its own architecture (evaluation only).
test-portable-linux-aarch64-eval:
    @bash "{{root-dir}}/tests/portable-linux-aarch64-eval-test"

# Evaluate the dev shells a macOS release job enters, on aarch64-darwin, so a
# Linux-only package in them fails here and not in a release run.
test-darwin-devshell-eval:
    @bash "{{root-dir}}/tests/darwin-devshell-eval-test"

# Every repo-root assets/ file the WebUI imports must be copied into the hermetic
# Nix WebUI build source (nix/webui-csr.nix), or the Nix build fails where the
# ordinary one passes.
test-webui-csr-assets-contract:
    @bash "{{root-dir}}/tests/webui-csr-assets-contract"

# The service worker's notes bundle (webui/app/sw-notes.config.ts) compiles its
# `t` tags: built through Vite with and without the l10n plugin.
test-webui-sw-notes-bundle:
    @node "{{root-dir}}/tests/webui-sw-notes-bundle.test.mjs"

# notify must not resolve with macos_kqueue for macOS: ah-agents names
# notify::FsEventWatcher, which kqueue removes (checked from Linux).
test-notify-macos-backend-contract:
    @bash "{{root-dir}}/tests/notify-macos-backend-contract"

# The macOS CLI launcher (cli/ah-launcher) finds the bundled `ah` when started
# through symbolic links, as the Homebrew cask links it; runs on Linux and macOS.
test-macos-launcher-links:
    @python3 "{{root-dir}}/tests/macos_launcher_links_test.py"

# Pin the memory budget of the three Linux arm64 release jobs (one compiler at a time).
test-arm64-release-parallelism-contract:
    @python3 "{{root-dir}}/tests/arm64_release_parallelism_contract.py"

# Every Rust target a Windows release job builds must be carried by the rustc
# its Reprobuild dev env realizes for that runner. Reads the sibling reprobuild
# checkout (REPROBUILD_SOURCE_ROOT or ../reprobuild); not in CI's lint job,
# which has no reprobuild checkout.
test-windows-rust-target-std-contract:
    @python3 "{{root-dir}}/tests/windows_rust_target_std_contract.py"

# repro.nim names `oq` and the reprobuild-packages revision repro.lock pins
# realizes it, at a version in range, for every platform oq ships for
# (Windows x64 and arm64 included). Reads the sibling reprobuild-packages
# checkout (REPROBUILD_PACKAGES_ROOT or ../reprobuild-packages) and exits
# 2 without one; not in CI's lint job, which has no reprobuild-packages checkout.
test-repro-dev-env-oq-contract:
    @python3 "{{root-dir}}/tests/repro_dev_env_oq_contract.py"

# The macOS app's claude-code-acp runs from the bundle with Electron as
# Node.js (K1 (a)): the staging, the launcher, the release and fleet signing
# wiring and the release check script, against fixtures; runs anywhere.
test-macos-claude-code-acp-contract:
    @python3 "{{root-dir}}/tests/macos_claude_code_acp_contract.py"

# The same, plus: build this host's ai-coding-agents, stage it and run the real
# adapter through the launcher, with the host's Node.js standing in for Electron.
test-macos-claude-code-acp-staging:
    @python3 "{{root-dir}}/tests/macos_claude_code_acp_contract.py" --stage-host

# Pin the macOS release to the prebuilt codex and an explicit job time limit
# (evaluates the aarch64-darwin bundle; builds nothing).
test-macos-release-codex-contract:
    @python3 "{{root-dir}}/tests/macos_release_codex_contract.py"

# The fleet-pin signing workflow (specs/Packaging.md PKG-AREQ9, BPP-M4 (a)):
# its trigger, secrets and step order, the step helpers' decisions and the
# fleet store script (stub rclone). Runs anywhere; the signing itself needs
# a dispatched run on a macOS runner.
test-macos-fleet-signing-contract:
    @python3 "{{root-dir}}/tests/macos_fleet_signing_contract_test.py"

# The emergency lane's device gate (specs/Packaging.md PKG-AREQ8 items 3 and
# 8, BPP-M4 (a) and (d)): a development profile that does not list the Mac's
# provisioning UDID is refused, naming the UDID and the last CI-signed app.
test-macos-dev-profile-device-gate:
    @python3 "{{root-dir}}/tests/macos_dev_profile_device_gate_test.py"

# The post-deploy check `ah system check-macos-install` (specs/Packaging.md
# PKG-AREQ8, BPP-M4 (c)) against a scripted Mac, and the privileged daemon's
# installer against a temporary root (it stages the daemon out of the bundle
# and never writes inside it). Runs anywhere; the real run is the check on a
# fleet Mac after a deploy.
test-macos-fleet-activation:
    "{{root-dir}}/scripts/run-test-suite.sh" cargo nextest run -p ah-macos-install-check
    "{{root-dir}}/scripts/run-test-suite.sh" cargo nextest run -p ah-fs-snapshots-daemon --bin ah-fs-snapshots-daemon -E 'test(/^install::/)'
    "{{root-dir}}/scripts/run-test-suite.sh" cargo nextest run -p ah-cli --lib -E 'test(/check_macos_install/)'
    cd "{{root-dir}}/electron-app" && yarn exec playwright test --project=unit src/main/__tests__/daemon-binary.test.ts

# The same contract, plus: build this host's ai-coding-agents, stage it with
# build-ai-agents-darwin's staging script and run the staged codex without Nix
# (downloads upstream's codex; the wrapper shape is the same on every system).
test-macos-release-codex-staging:
    @python3 "{{root-dir}}/tests/macos_release_codex_contract.py" --stage-host

# Report the version each public release channel serves (default: latest tag).
# Probes the live channels anonymously; exits non-zero if any lags or is unreadable.
[positional-arguments]
check-public-channels *args:
    @"{{root-dir}}/scripts/check-public-channels.sh" "$@"

# Validate that every Windows ah.exe build compiles whisper.cpp's ggml portably.
test-windows-ggml-portable:
    @python3 "{{root-dir}}/tests/windows_ggml_portable_contract.py"

# AHE-M1: validate that the Electron build workflow builds exactly the tag
# electron/build.toml names, applies every patch or fails, never runs inside
# release.yml, and records each archive's hash (electron_build_contract).
test-electron-build-contract:
    @bash "{{root-dir}}/tests/electron-build-contract-test"

# Validate the shared CI repository identity and benchmark workflow boundary.
test-devops-modules-ci-contract:
    @bash "{{root-dir}}/tests/devops-modules-ci-contract-test"

# Validate that every workflow job running yarn checks out the private
# submodules with a scoped, read-only, unpersisted App token.
test-private-submodule-checkout-contract:
    @bash "{{root-dir}}/tests/private-submodule-checkout-contract-test"

# Validate that no workflow passes repro a REPROBUILD_* path with a `..`
# segment, which repro v0.2.10+ refuses, and that release.yml's Windows x64
# job exports REPROBUILD_REPO_ROOT before its first repro step.
test-workflow-reprobuild-paths-contract:
    @bash "{{root-dir}}/tests/workflow-reprobuild-paths-contract-test"

# Validate that every workflow runs metacraft-github-actions' setup-reprobuild
# and setup-dev-env from a checkout at the `mga-ref` dispatch input (default
# `dev`), so a failed run can be replayed at the revision it used.
test-workflow-action-pins-contract:
    @python3 "{{root-dir}}/tests/workflow_action_pins_contract.py"

# Run before a dry run of release.yml: branches without CI (such as `agents`)
# run none of these tests. It builds no release.
#
# Run the contract tests of the release workflows at once.
test-release-contracts:
    @python3 "{{root-dir}}/tests/release_contracts.py"

# Validate that the manual release publisher keeps least-privilege tokens,
# env-only inputs and a fail-closed expected artifact set.
test-publish-release-workflow-contract:
    @bash "{{root-dir}}/tests/publish-release-workflow-contract-test"

# DBISO-M1: validate that release.yml builds with AH_BUILD_CHANNEL=release only
# after its ancestry check against release-refs.toml and a clean checkout
# (release_workflow_checks_ancestry_against_release_refs).
test-release-channel-ancestry-contract:
    @bash "{{root-dir}}/tests/release-channel-ancestry-contract-test"

# DBISO-M5: the migration gates of specs/Database-Promotion-Gates.md in
# synthetic repositories: the range check of the promotion gate (renumber,
# edit, deletion, back-dated addition, collisions, recomputed manifest lines,
# merges, the statement allow-list, flatten registration, the stable check,
# SKIP ignored), the commit hook, and the release-tag warning of the push hook
# (also driven through prek). One log per test under
# .result/test-logs/migration-hooks/.
test-migration-range-check:
    cd "{{root-dir}}" && python3 -m unittest -q scripts.test_check_migrations_append_only

# The milestone hooks build `ah` only for a commit that stages code, and every
# cargo-starting hook refuses below a free-disk floor
# (scripts/hooks/ah_lint_gate.py, cargo_disk_guard.py). Synthetic repositories,
# stub cargo/ah/df: nothing builds and no disk is filled.
test-ah-lint-gate:
    cd "{{root-dir}}" && python3 -m unittest -q scripts.test_ah_lint_gate

# The git hook installer's facet composition (scripts/install-git-hooks.sh,
# specs/Repository-Git-Hooks.md): the facet beside the vendored dispatcher,
# the migrations, refusals and report, against a stub Reprobuild installer.
# Fixture repositories with their own HOME and git config; stub prek and stub
# nix-env.sh; one log per test under .result/test-logs/git-hook-install/.
test-git-hook-install:
    cd "{{root-dir}}" && python3 -m unittest -q scripts.test_install_git_hooks

# The landing queue for `agents` (scripts/land_queue.py): real git
# repositories, two concurrent queue instances, races, R1-R3, conflicts, red
# attribution, timeouts and restarts with a recording gate; then the real
# clippy gate in the gate tests' seven-crate fixture (docs-only skip, crate
# change linted, a crate broken through a dependency it never touched, a lost
# race that reuses the passed tree); then its trust boundary, item by item
# (scripts/test_land_queue_security.py: reviewed shas, the pushed batch, the
# managed hook, the record store, the lease, notices, protected branches,
# the mode, submodule URLs).
test-land-queue:
    cd "{{root-dir}}" && python3 -m unittest -q scripts.test_land_queue scripts.test_land_queue_security

# RunQuota is the only CPU and memory authority of a test run
# (tests/runquota_bridge_test.py): the real scripts/run-test-suite.sh,
# runquota-bridge.sh and nextest guard over a 12-crate fixture workspace,
# against a private runquotad with 3 slots; sampled peaks of rustc and test
# processes within the grant, no systemd-run scope, the AH_TEST_MEMORY_LIMIT
# reservation on the lease, `--profile single` still serial, and the bridges
# on the Justfile's cargo-build and Playwright recipes. `--mutate NAME`
# (restore-cgroup, bridge-off, justfile-no-bridge, serial-profile-ignored)
# must print MUTATION KILLED.
#
# NOT RUN IN CI: CI's dev shell has no `runquota` with the `run` and
# `jobserver` verbs, and the test exits 3 ("not run") without one rather than
# passing. Run it locally after changing the wrapper, the bridge or the
# recipes that carry it.
[positional-arguments]
test-runquota-bridge *args:
    python3 -I "{{root-dir}}/tests/runquota_bridge_test.py" "$@"

# The landing queue's own health (gate host, user unit, running since,
# heartbeat, depth, last landing) and, per registered branch, its last landing
# and recent bounces, read from the workspace record store. `--branch <b>`
# shows that branch only, without the queue's health.
land-status *args:
    cd "{{root-dir}}" && python3 scripts/land_queue.py status {{args}}

# DBISO-M5: validate that migration-promotion-gate.yml runs the range check on
# pull requests into dev and stable and in the merge queue, directly (no SKIP),
# with full history; executes the step and rejects its regressions.
test-migration-promotion-gate-contract:
    @bash "{{root-dir}}/tests/migration-promotion-gate-contract-test"

# Prove the stray-test-binary reaper cannot shoot a live test run.
#
# The property is asymmetric: a missed stray costs some disk until the next
# sweep, a false positive destroys a suite that may have been running for over
# an hour. The load-bearing case runs with the age gate fully open and asserts
# that a supervised binary is still not a candidate.
test-reap-orphan-test-binaries:
    @bash "{{root-dir}}/tests/reap-orphan-test-binaries-test"

# Cover the two reclamation blind spots in the cargo-target sweep: the 24h age
# default that spares exactly what a just-finished run wrote, and the
# `-working` session a killed rustc leaves behind to shield its crate dir
# forever. Asserts in the same breath that a live build is never disturbed.
# Then the LRU eviction of whole target dirs: least-recently-used first until
# the cap and free-space floor hold, never a dir a live process holds (cwd, fd,
# mmap, exe, argv, CARGO_TARGET_DIR, flock) or the current shell's, and the
# detached, rate-limited, locked launch the dev shell performs. Then the
# pruning inside one target dir, on a real two-crate fixture that two
# revisions build into: within its cap, the current revision rebuilds
# nothing, and held artifacts, a live session's units and everything outside
# the root survive. Both deleting sweeps also run through the lsof holder
# backend macOS uses (AH_CARGO_TARGET_HOLDERS=lsof) and with their age rules.
# Then the run bound of the two deleting scripts (CTL-AREQ11): a sweep, or a
# unit prune holding a profile's .cargo-lock, that hangs (reproduced: a
# subshell deadlocked on its own pipe, as on m3 in 2026-11) is stopped by
# --max-run-seconds and releases its locks, and a lock held past its holder's
# bound is reported, never broken; on macOS as well as Linux.
# Last, the scheduled entry point over a whole root, and its flake package
# outside the dev shell (`nix build .#cargo-target-prune`).
test-sweep-cargo-target:
    @bash "{{root-dir}}/tests/sweep-cargo-target-test"
    @bash "{{root-dir}}/tests/sweep-cargo-target-lru-test"
    @bash "{{root-dir}}/tests/cargo-target-run-bound-test"
    @bash "{{root-dir}}/tests/prune-cargo-target-units-test"
    @bash "{{root-dir}}/tests/prune-cargo-target-root-test"

# Validate current executable flake outputs and fail-closed installer evaluation.
test-nix-flake-output-contract:
    @"{{root-dir}}/tests/nix-flake-output-contract-test"

# DBISO-M1: from a committed snapshot of the working tree, `ah` and
# `agent-harbor` report `channel dev` with a checkout id derived from the flake
# revision and `ah-release` and `agent-harbor-release` report `channel release`;
# every Cargo build in each release output's closure (also the aarch64-darwin
# `agent-harbor-macos-app-release`, by evaluation) is release-channel; from a
# dirty tree or a `path:` source every release output fails to evaluate.
# Builds the CLI twice with Nix, plus the release daemons.
test-nix-package-channel:
    @"{{root-dir}}/tests/nix-package-channel-test"

# Real portable release selector, committed-source checks and Cargo closures.
test-electron-linux-release-channels:
    @python3 "{{root-dir}}/tests/electron_linux_release_channels.py"

# Every release recipe builds, and refuses to package without, the preloads and
# renderers the Electron windows load, and stages ah-lib's runtime before
# electron-builder; each Windows recipe builds only its own architecture.
# `--contract-only` skips the real build.
[positional-arguments]
test-electron-build-outputs *args:
    @python3 "{{root-dir}}/tests/electron_build_outputs_test.py" "$@"

# The release jobs' read-back of the packaged app's version and revision stamp
# (scripts/check-electron-app-stamp.py; specs/Packaging.md § "Version and
# revision stamp"). The asar cases need the JS dependencies; AH_REQUIRE_ASAR=1
# makes their absence a failure.
test-electron-app-stamp-check:
    @python3 "{{root-dir}}/tests/electron_app_stamp_check_test.py"

# Release outputs stay GC-rooted until copied. Uses the real Nix store with a
# handful of tiny fixture paths.
test-nix-gc-roots:
    @python3 "{{root-dir}}/tests/nix_gc_roots_test.py"

# Keep ah-cli's compile-time macOS launchd unit inside the filtered Nix
# workspace source without admitting the whole packaging tree.
test-macos-server-plist-fileset-contract:
    @"{{root-dir}}/tests/macos-server-plist-fileset-contract-test"

# Validate that every file a Rust crate embeds at compile time (include_str!,
# include_bytes!, rust-embed's #[folder]) is in the Nix Rust source.
test-rust-nix-source-includes:
    @python3 -I "{{root-dir}}/tests/rust_nix_source_includes_contract.py"

# Validate the shared crates.io CDN policy without evaluating the private root flake.
test-cargo-registry-failure-artifact-contract:
    @"{{root-dir}}/tests/cargo-registry-failure-artifact-contract-test"

# The full Cargo registry gate remains mandatory after its fast CI diagnostic
# source oracle; this test includes the real fixed-output/offline verification.
test-cargo-registry-fod-contract:
    @"{{root-dir}}/tests/cargo-registry-fod-contract-test"

# The real policy gate also runs the fast cold/warm oracle before Nix evaluation.
test-cargo-registry-contract:
    @"{{root-dir}}/tests/cargo-registry-contract-test"

# Validate milestone hooks against relocated and default Cargo target directories.
test-milestone-hook-target-contract:
    @"{{root-dir}}/tests/milestone-hook-target-contract-test"

# Keep public-library Extras integration tests inside required Unix CI.
test-extras-ci-coverage-contract:
    @bash "{{root-dir}}/tests/extensions-ci-coverage-contract-test" "{{just_executable()}}"

# CI runs on `agents`, and the Linux integration suites run where their
# capabilities are (ci.yml `test` and `sandbox-isolation`).
test-agents-branch-ci-contract:
    @bash "{{root-dir}}/tests/agents-branch-ci-contract-test" "{{just_executable()}}"

# Exercise the real shared hook, including exact vendored-byte approval.
test-large-file-hook:
    @python3 "{{root-dir}}/tests/large_file_hook_tests.py"

# The public connector-host registration rule, against the platform constants
# that the refusal message interpolates (TPWI M28, M15 residual 3).
#
# A **job rather than a test** for the reason
# `check-cross-tree-generated-artifacts` is: the rule's text is a constant in the
# platform crate and the public guide is a file here, so the comparison needs
# both trees. A Rust test in `platform` reading this repository breaks a
# standalone `platform` checkout, and a check that skips when `platform/` is
# absent is a false green — so this errors instead.
check-connector-host-doc:
    @python3 "{{root-dir}}/tests/connector_host_doc_contract.py"

# Real hosted production-readiness browser gate: build the exact CSR bundle,
# serve it from the production Server path over a fresh PostgreSQL database,
# and drive it with Chromium using a real DB-backed cookie session.
test-production-hosted-webui-browser-e2e: webui-build-csr
    AHPR_BROWSER_E2E=1 \
      AH_WEBUI_DIR="{{root-dir}}/webui/app/dist/client" \
      "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- \
      "{{root-dir}}/scripts/run-test-suite.sh" \
      "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c \
      'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run \
        -p ah-rest-server --profile single --test hosted_boot_pg \
        rest_server_agent_execution_routes_stay_reachable --no-tests=fail'

# Run all Electron GUI checks (lint, type-check)
electron-check:
    just electron-lint
    just electron-type-check

# Build WebUI in CSR mode (static build for Electron/subprocess architecture)
webui-build-csr:
    @echo "Building WebUI in CSR mode..."
    cd webui/app && ./scripts/build-csr.sh

# Manual test: Build CSR, start mock server, launch Electron
manual-test-electron:
    @echo "🔨 Building CSR static files..."
    just webui-build-csr
    @echo "🏗️  Building Rust mock server..."
    cargo build -p ah-rest-server --bin mock_server
    @echo "🔨 Building Electron app..."
    cd electron-app && yarn build:dev
    @echo "🚀 Starting mock server and Electron..."
    @echo "   Mock server: http://localhost:3001"
    @echo "   Press Ctrl+C to stop"
    @echo ""
    @# Start Rust mock server in background, then launch Electron directly
    @# Launch Electron via helper script that resolves binary path through PnP
    @# --webui enables serving the embedded static assets
    @# WEBUI_URL tells Electron to use the mock server instead of starting ah webui subprocess
    @trap 'kill %1' EXIT; \
      {{target_dir}}/debug/mock_server --bind 127.0.0.1:3001 --cors --webui & \
      sleep 2 && \
      cd electron-app && WEBUI_URL=http://localhost:3001 yarn node scripts/launch-electron.mjs dist-electron/index.js

# Production-like test: Build full stack and launch Electron with bundled `ah` binary
# This simulates the actual production app bundle layout:
#   1. Build WebUI CSR (static files embedded into `ah` binary)
#   2. Build `ah` CLI with embedded webui assets
#   3. Build Electron app
#   4. Copy `ah` binary to dist-electron/cli/ (simulates app bundle resources)
#   5. Launch Electron - it spawns `ah webui` from the bundled binary
manual-test-electron-production:
    @echo "🔨 Building WebUI CSR static files..."
    just webui-build-csr
    @echo "🏗️  Building ah CLI with embedded webui..."
    cargo build -p ah-cli --release
    @echo "🔨 Building Electron app..."
    cd electron-app && yarn build:dev
    @echo "📦 Copying CLI binary to simulate app bundle..."
    cd electron-app && ./scripts/copy-cli-binary.sh release
    @echo "🚀 Launching Electron (will spawn ah webui from bundled binary)..."
    @echo "   This simulates production: Electron spawns ah webui itself"
    @echo "   Press Ctrl+C to stop"
    @echo ""
    cd electron-app && yarn node scripts/launch-electron.mjs dist-electron/index.js

# macOS / Xcode Targets
# ====================

# Build the AgentHarborFSKitExtension from adapters directory (release mode)
build-agentharborfs-extension:
    cd adapters/macos/xcode/AgentHarborFSKitExtension && ./build.sh

# Build the AgentHarborFSKitExtension in debug mode
build-agentharborfs-extension-debug:
    cd adapters/macos/xcode/AgentHarborFSKitExtension && CONFIGURATION=debug ./build.sh

# Build the AgentHarborFSKitExtension in release mode
build-agentharborfs-extension-release:
    cd adapters/macos/xcode/AgentHarborFSKitExtension && CONFIGURATION=release ./build.sh

# Build the AgentHarborFSKitExtension as universal binary (arm64 + x86_64)
# Required for macOS Electron universal builds
build-agentharborfs-extension-universal:
    cd adapters/macos/xcode/AgentHarborFSKitExtension && ARCH=universal CONFIGURATION=release ./build.sh

# Test the FSKit extension's open-record table (specs/AgentHarborFS/
# AgentHarborFS-FsKit-Adapter.md § Open Records). The table is its own pure
# Swift package, so this neither builds nor links the Rust core. macOS only:
# it runs `swift test` on the system Xcode toolchain, as the extension build
# does (scripts/system-swift-build.sh says why). Build output stays in the
# package's own `.build/`, which git ignores.
test-fskit-open-records:
    ./scripts/system-swift-build.sh --test adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSOpenRecords

# Build the AgentHarbor Xcode project (includes embedded AgentHarborFSKitExtension)
build-agent-harbor-xcode:
    @echo "🔨 Building AgentHarborFSKitTestHost macOS app with proper code signing..."
    just build-agentharborfs-extension-debug
    cd apps/macos/AgentHarbor && (test -d AgentHarbor.xcodeproj || (echo "❌ Xcode project not found at apps/macos/AgentHarbor/AgentHarbor.xcodeproj" && echo "💡 Run 'just setup-agent-harbor-xcode' to create it" && exit 1))
    @echo "🔐 Building with Manual signing and provisioning profile..."
    cd apps/macos/AgentHarbor && xcodebuild build \
        -project AgentHarbor.xcodeproj \
        -scheme AgentHarbor \
        -configuration Debug \
        -arch arm64 \
        CODE_SIGN_STYLE=Manual \
        DEVELOPMENT_TEAM={{ APPLE_DEVELOPMENT_TEAM }} \
        CODE_SIGN_IDENTITY="{{ APPLE_CODE_SIGN_IDENTITY }}" \
        PROVISIONING_PROFILE_SPECIFIER="{{ APPLE_PROVISIONING_PROFILE }}"
    @echo "✅ AgentHarbor (Xcode build) completed successfully!"

# Set up the Xcode project for AgentHarbor (run once after cloning)
setup-agent-harbor-xcode:
    @echo "🔧 Setting up AgentHarbor Xcode project..."
    @echo "Generating Xcode project from project.yml using XcodeGen..."
    cd apps/macos/AgentHarbor && xcodegen generate
    @echo ""
    @echo "✅ Xcode project generated successfully!"
    @echo "You can now open AgentHarbor.xcodeproj in Xcode or run:"
    @echo "  just build-fskit-test-host"

# Build the FSKit test host app (debug build for development)
build-fskit-test-host:
    just build-agentharborfs-extension-debug
    @echo "🔨 Building AgentHarborFSKitTestHost macOS app with Swift Package Manager (debug)..."
    ./scripts/system-swift-build.sh apps/macos/AgentHarbor --configuration debug
    @echo "📦 Creating proper app bundle structure..."
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost.app/Contents/MacOS"
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost.app/Contents/Resources"
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost.app/Contents/Extensions"
    @echo "📝 Copying executable to app bundle..."
    cp "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost" "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost.app/Contents/MacOS/"
    @echo "📦 Copying extension to app bundle..."
    # FSKit extensions should be in Extensions/, not PlugIns/
    cp -R "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension.appex" "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost.app/Contents/Extensions/"
    @echo "📝 Processing and copying Info.plist..."
    sed -e 's/{{ "$" }}(EXECUTABLE_NAME)/AgentHarborFSKitTestHost/g' \
        -e 's/{{ "$" }}(PRODUCT_NAME)/AgentHarborFSKitTestHost/g' \
        -e 's/{{ "$" }}(MACOSX_DEPLOYMENT_TARGET)/15.4/g' \
        "apps/macos/AgentHarbor/AgentHarbor/Info.plist" > "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost.app/Contents/Info.plist"
    @if [ "{{ SKIP_CODESIGN }}" = "1" ]; then \
        echo "⏭️  Skipping code signing (SKIP_CODESIGN=1)"; \
    elif [ -z "{{ CODESIGN_IDENTITY }}" ]; then \
        echo "❌ CODESIGN_IDENTITY is not set. Cannot sign the app bundle."; \
        echo "💡 Run 'just user-setup' to auto-detect your signing certificate,"; \
        echo "   or set CODESIGN_IDENTITY in ~/.config/agent-harbor-dev/env"; \
        exit 1; \
    else \
        echo "🔐 Signing extension bundle..."; \
        codesign --force --sign "{{ CODESIGN_IDENTITY }}" \
            --entitlements "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFSKitExtension.entitlements" \
            --timestamp \
            --options runtime \
            --deep \
            "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost.app/Contents/Extensions/AgentHarborFSKitExtension.appex"; \
        echo "🔐 Signing app bundle..."; \
        codesign --force --sign "{{ CODESIGN_IDENTITY }}" \
            --entitlements "apps/macos/AgentHarbor/AgentHarbor/AgentHarbor.entitlements" \
            --timestamp \
            --options runtime \
            --deep \
            "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost.app"; \
    fi
    @echo "✅ AgentHarborFSKitTestHost (debug) built and signed successfully!"
    @echo "📱 App bundle location: apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost.app"

# Build the complete AgentHarborFSKitTestHost macOS app (release build)
build-fskit-test-host-release:
    just build-agentharborfs-extension-release
    @echo "🔨 Building AgentHarborFSKitTestHost macOS app with Swift Package Manager (release)..."
    ./scripts/system-swift-build.sh apps/macos/AgentHarbor --configuration release
    @echo "📦 Creating proper app bundle structure..."
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/MacOS"
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Resources"
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions"
    @echo "📝 Copying executable to app bundle..."
    cp "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost" "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/MacOS/"
    @echo "📦 Copying extension to app bundle..."
    # FSKit extensions should be in Extensions/, not PlugIns/
    cp -R "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension.appex" "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions/"
    @echo "📝 Processing and copying Info.plist..."
    sed -e 's/{{ "$" }}(EXECUTABLE_NAME)/AgentHarborFSKitTestHost/g' \
        -e 's/{{ "$" }}(PRODUCT_NAME)/AgentHarbor/g' \
        -e 's/{{ "$" }}(MACOSX_DEPLOYMENT_TARGET)/15.4/g' \
        "apps/macos/AgentHarbor/AgentHarbor/Info.plist" > "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Info.plist"
    @if [ "{{ SKIP_CODESIGN }}" = "1" ]; then \
        echo "⏭️  Skipping code signing (SKIP_CODESIGN=1, signing handled externally)"; \
    elif [ -z "{{ CODESIGN_IDENTITY }}" ]; then \
        echo "❌ CODESIGN_IDENTITY is not set. Cannot sign the app bundle."; \
        echo "💡 Run 'just user-setup' to auto-detect your signing certificate,"; \
        echo "   or set CODESIGN_IDENTITY in ~/.config/agent-harbor-dev/env"; \
        exit 1; \
    else \
        echo "🔐 Signing extension bundle..."; \
        codesign --force --sign "{{ CODESIGN_IDENTITY }}" \
            --entitlements "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFSKitExtension.entitlements" \
            --timestamp \
            --options runtime \
            --deep \
            "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions/AgentHarborFSKitExtension.appex"; \
        echo "🔐 Signing app bundle..."; \
        codesign --force --sign "{{ CODESIGN_IDENTITY }}" \
            --entitlements "apps/macos/AgentHarbor/AgentHarbor/AgentHarbor.entitlements" \
            --timestamp \
            --options runtime \
            --deep \
            "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app"; \
    fi
    @echo "✅ AgentHarborFSKitTestHost (release) built successfully!"
    @echo "📱 App bundle location: apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app"

# Build AgentHarborFSKitTestHost (release) with ad-hoc signing for local development
build-fskit-test-host-release-adhoc:
    just build-agentharborfs-extension-release
    @echo "🔨 Building AgentHarborFSKitTestHost macOS app with Swift Package Manager (release)..."
    ./scripts/system-swift-build.sh apps/macos/AgentHarbor --configuration release
    @echo "📦 Creating proper app bundle structure..."
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/MacOS"
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Resources"
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions"
    @echo "📝 Copying executable to app bundle..."
    cp "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost" "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/MacOS/"
    @echo "📦 Copying extension to app bundle..."
    cp -R "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension.appex" "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions/"
    @echo "📝 Processing and copying Info.plist..."
    sed -e 's/{{ "$" }}(EXECUTABLE_NAME)/AgentHarborFSKitTestHost/g' \
        -e 's/{{ "$" }}(PRODUCT_NAME)/AgentHarbor/g' \
        -e 's/{{ "$" }}(MACOSX_DEPLOYMENT_TARGET)/15.4/g' \
        "apps/macos/AgentHarbor/AgentHarbor/Info.plist" > "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Info.plist"
    @echo "🔐 Signing extension bundle with ad-hoc signature (local development)..."
    codesign --force --sign - \
        --entitlements "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFSKitExtension.entitlements" \
        --deep \
        "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions/AgentHarborFSKitExtension.appex"
    @echo "🔐 Signing app bundle with ad-hoc signature..."
    codesign --force --sign - \
        --entitlements "apps/macos/AgentHarbor/AgentHarbor/AgentHarbor.entitlements" \
        --deep \
        "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app"
    @echo "✅ AgentHarbor (release, ad-hoc signed) built successfully!"
    @echo "📱 App bundle location: apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app"
    @echo "⚠️  Note: Ad-hoc signed apps only work on this machine for local development"

# Build AgentHarborFSKitTestHost (release) with Apple Development signing and provisioning profile for FSKit development
build-fskit-test-host-release-dev:
    just build-agentharborfs-extension-release
    @echo "🔨 Building AgentHarborFSKitTestHost macOS app with Swift Package Manager (release)..."
    ./scripts/system-swift-build.sh apps/macos/AgentHarbor --configuration release
    @echo "📦 Creating proper app bundle structure..."
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/MacOS"
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Resources"
    mkdir -p "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions"
    @echo "📝 Copying executable to app bundle..."
    cp "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost" "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/MacOS/"
    @echo "📦 Copying extension to app bundle..."
    cp -R "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension.appex" "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions/"
    @echo "📝 Processing and copying Info.plist..."
    sed -e 's/{{ "$" }}(EXECUTABLE_NAME)/AgentHarborFSKitTestHost/g' \
        -e 's/{{ "$" }}(PRODUCT_NAME)/AgentHarbor/g' \
        -e 's/{{ "$" }}(MACOSX_DEPLOYMENT_TARGET)/15.4/g' \
        "apps/macos/AgentHarbor/AgentHarbor/Info.plist" > "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Info.plist"
    @echo "📦 Embedding provisioning profile..."
    @./scripts/find-provisioning-profile.sh --copy-to "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/embedded.provisionprofile" {{ APPLE_PROVISIONING_PROFILE }}
    @echo "📦 Embedding FSKit extension provisioning profile..."
    @./scripts/find-provisioning-profile.sh --copy-to "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/embedded.provisionprofile" {{ APPLE_FSKIT_PROVISIONING_PROFILE }}
    @echo "🧹 Removing existing signature from extension..."
    @codesign --remove-signature "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions/AgentHarborFSKitExtension.appex" || true
    @echo "🔐 Signing extension binary (inside-out)..."
    codesign --force --sign "{{ CODESIGN_IDENTITY }}" \
        --options runtime \
        "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/MacOS/AgentHarborFSKitExtension"
    @echo "🔐 Signing extension bundle..."
    codesign --force --sign "{{ CODESIGN_IDENTITY }}" \
        --entitlements "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFSKitExtension.entitlements" \
        --options runtime \
        "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app/Contents/Extensions/AgentHarborFSKitExtension.appex"
    @echo "🔐 Signing app bundle with Apple Development certificate..."
    codesign --force --sign "{{ CODESIGN_IDENTITY }}" \
        --entitlements "apps/macos/AgentHarbor/AgentHarbor/AgentHarbor.entitlements" \
        --deep \
        "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app"
    @echo "✅ AgentHarbor (release, development signed) built successfully!"
    @echo "📱 App bundle location: apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app"
    @echo "🔐 Signed with: {{ CODESIGN_IDENTITY }} (Apple Development)"
    @echo "📋 Provisioning profile: {{ APPLE_PROVISIONING_PROFILE }}"
    @echo "📋 FSKit provisioning profile: {{ APPLE_FSKIT_PROVISIONING_PROFILE }}"

# Sign a Nix-built `ah` package on this Mac with CODESIGN_IDENTITY (the FSKit
# signing identity) and install the signed copy as
# ~/.local/share/agent-harbor/signed-cli/current, so the device CA's Keychain
# item is held in the team's partition and survives upgrades (decision Q108,
# specs/Remote-LLM-Proxy-Trust.md § Keychain access after an upgrade).
#   just sign-macos-cli /nix/store/<hash>-agent-harbor-cli-<version>
#   just sign-macos-cli "$(dirname "$(dirname "$(readlink -f "$(command -v ah)")")")" --dry-run
[positional-arguments]
sign-macos-cli source *args:
    #!/usr/bin/env bash
    set -euo pipefail
    source="$1"
    shift
    export CODESIGN_IDENTITY="{{ CODESIGN_IDENTITY }}" CODESIGN_KEYCHAIN="{{ CODESIGN_KEYCHAIN }}"
    export APPLE_DEVELOPMENT_TEAM="{{ APPLE_DEVELOPMENT_TEAM }}"
    exec ./scripts/sign-macos-cli.sh --source "$source" "$@"

# The decisions of scripts/sign-macos-cli.sh, with stub codesign, security and
# nix-store (runs on any host).
test-sign-macos-cli:
    cd "{{root-dir}}" && python3 -m unittest -q scripts.test_sign_macos_cli

# The release check that the macOS app and DMG carry the Background Process
# bundle with its entitlements (scripts/check-macos-background-process.py), and
# the staging of a loadable ah-background (scripts/stage-darwin-cli-binaries.sh).
# Layout tests run on any host; the signature, DMG and staging tests need macOS.
test-check-macos-background-process:
    cd "{{root-dir}}" && python3 -m unittest -q scripts/test_check_macos_background_process.py

# gui_reports_missing_background_process, packaged part (specs/Agent-Harbor-GUI.md
# § "Background Process Problems", Tests). It launches the GUI, so it is not a
# hook; run it on a Mac against a built app, e.g. the Nix one:
#   just check-gui-reports-missing-background-process "<out>/Applications/Agent Harbor.app"
# Runs a copy of a packaged macOS app without ah-background (AH_HOME isolated) and checks it reports it
check-gui-reports-missing-background-process app_path:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: check-gui-reports-missing-background-process requires macOS"; \
        exit 1; \
    fi
    cd "{{root-dir}}" && ./scripts/check-gui-reports-missing-background-process.sh "{{ app_path }}"

# Sign a DMG file using the configured codesign identity.
# Uses the same keychain unlock + codesign pattern as the app signing recipe,
# ensuring identical behaviour on CI. Called from the release workflow's
# "Create DMG" step.
sign-dmg dmg_path:
    @if [ -z "{{ CODESIGN_IDENTITY }}" ]; then \
        echo "❌ CODESIGN_IDENTITY is not set. Cannot sign the DMG."; \
        exit 1; \
    fi
    @KEYCHAIN_FLAG=""; \
    if [ -n "{{ CODESIGN_KEYCHAIN }}" ]; then \
        /usr/bin/security unlock-keychain -p "{{ CODESIGN_KEYCHAIN_PASSWORD }}" "{{ CODESIGN_KEYCHAIN }}"; \
        /usr/bin/security set-key-partition-list -S apple-tool:,apple:,codesign: \
            -s -k "{{ CODESIGN_KEYCHAIN_PASSWORD }}" "{{ CODESIGN_KEYCHAIN }}" 2>&1 | tail -1; \
        /usr/bin/security list-keychains -d user -s "{{ CODESIGN_KEYCHAIN }}" /Library/Keychains/System.keychain; \
        KEYCHAIN_FLAG="--keychain {{ CODESIGN_KEYCHAIN }}"; \
        echo "Build keychain unlocked: {{ CODESIGN_KEYCHAIN }}"; \
    fi; \
    echo "=== Diagnostic: which codesign ==="; \
    which codesign; \
    echo "=== Diagnostic: keychain search list ==="; \
    /usr/bin/security list-keychains -d user; \
    echo "=== Diagnostic: find-identity in specific keychain ==="; \
    /usr/bin/security find-identity -v -p codesigning "{{ CODESIGN_KEYCHAIN }}"; \
    echo "=== Diagnostic: find-identity in search list ==="; \
    /usr/bin/security find-identity -v -p codesigning; \
    echo "=== Diagnostic: try ad-hoc signing first ==="; \
    /usr/bin/codesign --force --sign - "{{ dmg_path }}" && echo "Ad-hoc signing OK" || echo "Ad-hoc signing FAILED"; \
    echo "=== Diagnostic: try real signing with /usr/bin/codesign ==="; \
    echo "Identity: {{ CODESIGN_IDENTITY }}"; \
    echo "Keychain flag: $KEYCHAIN_FLAG"; \
    /usr/bin/codesign --force --sign "{{ CODESIGN_IDENTITY }}" $KEYCHAIN_FLAG \
        --timestamp \
        "{{ dmg_path }}"
    @echo "✅ DMG signed successfully: {{ dmg_path }}"

# Test the AgentHarborFSKitTestHost macOS app (builds and validates extension)
test-fskit-test-host:
    @echo "🧪 Testing AgentHarborFSKitTestHost macOS app..."
    just build-fskit-test-host-xcode || (echo "⚠️  Xcode build failed (likely environment issue), checking for existing app..." && find ~/Library/Developer/Xcode/DerivedData/AgentHarbor-*/Build/Products/Debug -name "AgentHarborFSKitTestHost.app" -type d -exec echo "📱 Using existing built app at {}" \;)

# Launch the debug build of AgentHarbor (its PID is recorded, so a later
# recipe can stop exactly this instance; see scripts/macos-app-instances.sh)
launch-fskit-test-host-debug:
    @echo "🚀 Launching AgentHarbor (debug build)..."
    ./scripts/macos-app-instances.sh open "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost.app"

# Launch the release build of AgentHarbor (its PID is recorded)
launch-fskit-test-host-release:
    @echo "🚀 Launching AgentHarbor (release build)..."
    ./scripts/macos-app-instances.sh open "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app"

# Install AgentHarbor to /Applications (required for FSKit extensions)
install-fskit-test-host: build-fskit-test-host
    @echo "📦 Installing AgentHarbor to /Applications..."
    @echo "⚠️  Stopping the instance a previous install launched (refuses if another one runs)..."
    ./scripts/macos-app-instances.sh stop /Applications/AgentHarborFSKitTestHost.app
    @echo "📋 Copying app bundle to /Applications..."
    cp -R "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarborFSKitTestHost.app" /Applications/
    @echo "✅ AgentHarbor installed to /Applications"
    @echo "🚀 Launching from /Applications..."
    ./scripts/macos-app-instances.sh open /Applications/AgentHarborFSKitTestHost.app

# Install AgentHarbor release build to /Applications
install-fskit-test-host-release: build-fskit-test-host-release
    @echo "📦 Installing AgentHarborFSKitTestHost (release) to /Applications..."
    @echo "⚠️  Stopping the instance a previous install launched (refuses if another one runs)..."
    ./scripts/macos-app-instances.sh stop /Applications/AgentHarborFSKitTestHost.app
    @echo "📋 Copying app bundle to /Applications..."
    cp -R "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app" /Applications/
    @echo "✅ AgentHarborFSKitTestHost (release) installed to /Applications"
    @echo "🚀 Launching from /Applications..."
    ./scripts/macos-app-instances.sh open /Applications/AgentHarborFSKitTestHost.app

# Deploy latest FSKit extension with development signing and provisioning profile
deploy-fskit-extension-dev:
    @echo "🔨 Building and deploying AgentHarbor with development signing (Apple Development + provisioning profile)..."
    @just build-fskit-test-host-release-dev
    @echo "📦 Installing AgentHarbor to /Applications..."
    @echo "⚠️  Checking that nothing runs from the bundles being replaced..."
    @# Both recipes install over /Applications/Agent Harbor.app, which may be
    @# the user's own running app (Electron or this build). Nothing here started
    @# it, so it is never killed: the recipe refuses until the user quits it.
    @# A test host an install recipe launched is stopped by its recorded PID.
    ./scripts/macos-app-instances.sh stop /Applications/AgentHarborFSKitTestHost.app
    ./scripts/macos-app-instances.sh stop "/Applications/Agent Harbor.app"
    @echo "🗑️  Removing old versions from /Applications..."
    -rm -rf "/Applications/Agent Harbor.app" 2>/dev/null || true
    -rm -rf "/Applications/AgentHarborFSKitTestHost.app" 2>/dev/null || true
    @echo "📋 Copying app bundle to /Applications..."
    cp -R "apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app" "/Applications/Agent Harbor.app"
    @echo "✅ AgentHarbor (development signed) installed to /Applications/Agent Harbor.app"
    @echo "🔄 Registering app bundle with LaunchServices..."
    /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "/Applications/Agent Harbor.app"
    @echo ""
    @echo "📋 FSKit Extension Deployment Complete!"
    @echo ""
    @echo "🔄 Restarting fskitd to clear extension blacklist..."
    ./scripts/restart-fskitd.sh
    @sleep 2
    @echo "🔧 Enabling FSKit extension..."
    cargo run -p ah-cli --bin ah -- system enable-extensions
    @echo ""
    @just verify-fskit-extension

# Deploy production Electron app with FSKit extension to /Applications
deploy-fskit-extension:
    @echo "🔨 Building Agent Harbor Electron app with FSKit extension..."
    just build-electron-macos
    @echo ""
    @echo "📦 Installing Agent Harbor to /Applications..."
    @echo "⚠️  Checking that nothing runs from the bundles being replaced..."
    @# Refuse, rather than kill, while anything runs from the bundles about to
    @# be deleted: the Electron app there is the user's, and this recipe did
    @# not start it. The check is by executable path inside each bundle
    @# (including Electron's helpers under Contents/Frameworks), never by
    @# process name or command-line pattern: `pkill -f "Agent Harbor.app/Contents/"`
    @# used to kill the user's app and any process that merely mentioned it.
    ./scripts/macos-app-instances.sh stop "/Applications/Agent Harbor.app"
    ./scripts/macos-app-instances.sh stop /Applications/AgentHarborFSKitTestHost.app
    @echo "🗑️  Removing old versions from /Applications..."
    -rm -rf "/Applications/Agent Harbor.app" 2>/dev/null || true
    -rm -rf "/Applications/AgentHarborFSKitTestHost.app" 2>/dev/null || true
    @echo "📋 Copying app bundle to /Applications..."
    ./scripts/install-electron-app.sh
    @echo "🔄 Registering app bundle with LaunchServices..."
    /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "/Applications/Agent Harbor.app"
    @echo ""
    @echo "📋 FSKit Extension Deployment Complete!"
    @echo ""
    @echo "🔄 Restarting fskitd to clear extension blacklist..."
    ./scripts/restart-fskitd.sh
    @sleep 2
    @echo "🚀 Launching Agent Harbor..."
    open "/Applications/Agent Harbor.app"
    @echo "⏳ Waiting for app to register with LaunchServices..."
    @sleep 3
    @echo "🔧 Enabling FSKit extension..."
    cargo run -p ah-cli --bin ah -- system enable-extensions

# Open System Settings to FSKit extension activation page
open-fskit-settings:
    @echo "🔧 Opening System Settings → Login Items & Extensions..."
    open "x-apple.systempreferences:com.apple.LoginItems-Settings.extension"

# Verify FSKit extension installation and registration status
verify-fskit-extension:
    @echo "🔍 Verifying FSKit Extension Installation..."
    @echo ""
    @if [ ! -d "/Applications/Agent Harbor.app" ]; then \
        echo "❌ Agent Harbor.app not found in /Applications"; \
        echo "   Run: just deploy-fskit-extension"; \
        exit 1; \
    fi
    @if [ ! -d "/Applications/Agent Harbor.app/Contents/Extensions/AgentHarborFSKitExtension.appex" ]; then \
        echo "❌ AgentHarborFSKitExtension.appex not found in app bundle"; \
        echo "   Extension path: /Applications/Agent Harbor.app/Contents/Extensions/"; \
        echo "   Run: just deploy-fskit-extension"; \
        exit 1; \
    fi
    @echo "✅ Agent Harbor.app installed at: /Applications/Agent Harbor.app"
    @echo "✅ FSKit extension bundle found at: /Applications/Agent Harbor.app/Contents/Extensions/AgentHarborFSKitExtension.appex"
    @echo ""
    @echo "🔍 Checking extension registration with system..."
    @pluginkit -m -v 2>/dev/null | grep -A 3 "AgentHarborFSKitExtension" || \
        echo "⚠️  Extension not yet registered with system (may need activation in System Settings)"
    @echo ""
    @echo "💡 To activate: just open-fskit-settings"

# Rebuild and redeploy FSKit extension (for development iteration)
redeploy-fskit-extension:
    @echo "🔄 Rebuilding and redeploying FSKit extension..."
    @just deploy-fskit-extension

# Build complete macOS app bundle with all components via orchestration script
# This is the preferred method for CI and release builds.
# Options:
#   ARCH=aarch64|x86_64|universal (default: aarch64)
#   RELEASE=true for release builds (default: debug)
# Example: ARCH=universal RELEASE=true just build-macos-bundle
build-macos-bundle:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-macos-bundle requires macOS"; \
        exit 1; \
    fi
    ./scripts/build-macos-bundle.sh \
        --arch ${ARCH:-aarch64} \
        $(if [ "${RELEASE:-}" = "true" ]; then echo "--release"; fi)

# Build macOS app bundle (release mode, aarch64)
# Convenience target for release builds on Apple Silicon
build-macos-bundle-release:
    RELEASE=true just build-macos-bundle

# Build macOS app bundle (universal binary - both aarch64 and x86_64)
# Creates a universal app bundle that runs natively on both Intel and Apple Silicon
build-macos-bundle-universal:
    ARCH=universal just build-macos-bundle

# Build macOS app bundle (universal release)
# Full production build for distribution
build-macos-bundle-universal-release:
    ARCH=universal RELEASE=true just build-macos-bundle

# Verify macOS app bundle structure and code signing
# Runs automated checks on a built app bundle
verify-macos-bundle bundle_path="apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarbor.app":
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: verify-macos-bundle requires macOS"; \
        exit 1; \
    fi
    ./scripts/verify-macos-bundle.sh "{{ bundle_path }}"

# Build macOS DMG installer from a signed app bundle
# This creates a compressed DMG with drag-to-Applications layout
# Options:
#   APP_PATH: Path to AgentHarbor.app (default: release build output)
#   OUTPUT_PATH: Output DMG file path (default: AgentHarbor-<version>.dmg)
#   CODESIGN_IDENTITY: Signing identity for DMG (optional)
# Example: just build-dmg
# Example: just build-dmg "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarbor.app"
build-dmg app_path="apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarborFSKitTestHost.app":
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-dmg requires macOS"; \
        exit 1; \
    fi
    @if [ -n "${CODESIGN_IDENTITY:-}" ]; then \
        ./scripts/build-dmg.sh --app "{{ app_path }}" --sign "$CODESIGN_IDENTITY"; \
    else \
        ./scripts/build-dmg.sh --app "{{ app_path }}"; \
    fi

# Build macOS DMG from debug app bundle
build-dmg-debug:
    just build-dmg "apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarbor.app"

# Build complete macOS release: app bundle + DMG
# This is the full release pipeline for local builds
# Builds the app bundle in release mode, then creates a signed DMG
build-macos-release:
    @echo "Building release app bundle..."
    just build-macos-bundle-release
    @echo ""
    @echo "Creating DMG installer..."
    just build-dmg

# Verify macOS DMG installer
# Checks that the DMG mounts correctly and contains expected contents
verify-dmg dmg_path:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: verify-dmg requires macOS"; \
        exit 1; \
    fi
    ./scripts/verify-dmg.sh "{{ dmg_path }}"

# Verify macOS code signing and notarization
# Checks that an app bundle or DMG is properly signed, notarized, and stapled.
# This validates:
#   - Code signature validity (codesign --verify)
#   - Notarization ticket stapling (stapler validate)
#   - Gatekeeper acceptance (spctl --assess)
#   - Correct entitlements for FSKit extension
# Options:
#   target: Path to .app bundle or .dmg file
#   --skip-gatekeeper: Skip spctl assessment (for unsigned builds)
#   --skip-notarization: Skip notarization checks (for local signing)
#   --verbose: Show detailed output from verification commands
verify-macos-signing target:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: verify-macos-signing requires macOS"; \
        exit 1; \
    fi
    ./scripts/verify-macos-signing.sh "{{ target }}"

# Verify macOS signing (skip notarization checks for local/development builds)
verify-macos-signing-local target:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: verify-macos-signing-local requires macOS"; \
        exit 1; \
    fi
    ./scripts/verify-macos-signing.sh --skip-notarization "{{ target }}"

# Verify macOS bundle has no Nix store dependencies
# Scans all Mach-O binaries in the bundle for /nix/store references in dylib paths.
# These would cause runtime failures on end-user machines that don't have Nix installed.
# Usage: just verify-macos-bundle-deps                        (auto-finds .app in electron-app/release/)
#        just verify-macos-bundle-deps path/to/AgentHarbor.app
verify-macos-bundle-deps app_path="":
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: verify-macos-bundle-deps requires macOS"; \
        exit 1; \
    fi
    @if [ -n "{{app_path}}" ]; then \
        ./scripts/verify-macos-bundle-deps.sh "{{app_path}}"; \
    else \
        APP=$$(find electron-app/release -name "*.app" -maxdepth 3 2>/dev/null | head -1) && \
        if [ -z "$$APP" ]; then \
            echo "No .app bundle found in electron-app/release/. Build first with: just build-electron-macos"; \
            exit 1; \
        fi && \
        echo "Auto-detected: $$APP" && \
        ./scripts/verify-macos-bundle-deps.sh "$$APP"; \
    fi

# Requires NOTARY_API_KEY, NOTARY_API_KEY_ID, NOTARY_API_ISSUER_ID env vars (same as CI).
# Run the full local release pipeline: build → sign → DMG → notarize → staple → verify
notarize-local *args:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: notarize-local requires macOS"; \
        exit 1; \
    fi
    ./scripts/notarize-local.sh {{ args }}

# Run the local Windows signing pipeline: build (signing inside electron-builder) → verify
# Requires WIN_CSC_LINK (local dev) or AZURE_CODE_SIGNING_ENDPOINT (production).
# Run `just user-setup` first to generate a self-signed certificate.
sign-windows-local *args:
    #!/usr/bin/env bash
    set -euo pipefail
    case "$(uname -s)" in
      MINGW*|MSYS*|CYGWIN*) ;;
      *) echo "Error: sign-windows-local requires Windows"; exit 1 ;;
    esac
    ./scripts/sign-windows-local.sh {{ args }}

# Verify Authenticode signature on a Windows executable or installer
verify-windows-signing target:
    #!/usr/bin/env bash
    set -euo pipefail
    case "$(uname -s)" in
      MINGW*|MSYS*|CYGWIN*) ;;
      *) echo "Error: verify-windows-signing requires Windows"; exit 1 ;;
    esac
    PWSH=$(command -v pwsh.exe 2>/dev/null || command -v powershell.exe)
    "$PWSH" -NoProfile -Command "Get-AuthenticodeSignature '{{ target }}' | Format-List Status, StatusMessage, SignerCertificate, TimeStamperCertificate"

# Generate DMG background image (requires ImageMagick)
# Creates a simple drag-to-Applications background image
generate-dmg-background:
    ./packaging/dmg/generate-background.sh

# Run basic FSKit extension integration test
# Tests complete mount/unmount lifecycle with filesystem operations
# Requires: AgentHarbor installed to /Applications and extension activated
test-fskit-basic-mount:
    @echo "🧪 Running FSKit basic mount integration test..."
    ./tests/fskit/test_basic_mount.sh

# TUI include patterns as a multiline string
REPOMIX_TUI_PATTERNS := replace("""
specs/AGENTS.md
specs/TUI-PRD.md
milestones/2026-12-09-TUI-Round4-Design.milestones.org
docs/archive/milestone-status/TUI.md
specs/TUI-Testing-Architecture.md
specs/REST-Service.md
specs/REST-Service.status.md
specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md
specs/Terminal-Multiplexers/tmux.md
specs/Terminal-Multiplexers/Kitty.md
specs/Terminal-Multiplexers/Multiplexer-Description-Template.md
crates/ah-rest-api-contract/**
crates/ah-rest-client/**
crates/ah-tui/**
crates/ah-tui-multiplexer/**
crates/ah-tui-test/**
crates/ah-mux-core/**
crates/ah-mux/**
crates/ah-test-scenarios/**
crates/ah-rest-client-mock/**
crates/ah-client-api/**
tests/scenarios/webui/**
""", "\n", ",")

# Create repomix bundle of all TUI-related files (specs + implementation)
repomix-tui *args:
    @echo "📦 Creating TUI repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-TUI.md \
        --style markdown \
        --header-text "TUI Complete Implementation and Specification" \
        --include "{{REPOMIX_TUI_PATTERNS}}" \
        {{args}}


# AgentHarborFS include patterns as a multiline string
REPOMIX_AGENTHARBORFS_PATTERNS := replace("""
specs/AgentHarborFS/**
resources/fskit/**
crates/agentharborfs-*/**
apps/macos/AgentHarbor/**
adapters/**
crates/ah-cli/src/agent/fs.rs
crates/ah-cli/src/agent/mod.rs
tests/tools/e2e_macos_fskit/**
""", "\n", ",")

# FUSE adapter include patterns as a multiline string
REPOMIX_AGENTHARBORFS_FUSE_PATTERNS := replace("""
specs/AgentHarborFS/**
docs/research/Compiling-and-Testing-FUSE-File-Systems.md
crates/agentharborfs-core/**
crates/agentharborfs-proto/**
crates/agentharborfs-fuse-host/**
crates/ah-cli/src/agent/fs.rs
crates/ah-cli/src/agent/mod.rs
tests/agentharborfs-daemon-backstore-integration/**
Justfile
flake.nix
.github/workflows/ci.yml
""", "\n", ",")

# AgentHarborFS interpose-specific include patterns as a multiline string
REPOMIX_AGENTHARBORFS_INTERPOSE_PATTERNS := replace("""
specs/AgentHarborFS/AgentHarborFS.md
specs/AgentHarborFS/AgentHarborFS-Core.md
specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md
specs/AgentHarborFS/macOS-FS-Hooks.md
crates/agentharborfs-core/**
crates/agentharborfs-proto/**
crates/agentharborfs-interpose-shim/**
crates/agentharborfs-e2e-tests/**
""", "\n", ",")

# Cloud/Browser automation include patterns as a multiline string
REPOMIX_CLOUD_AUTOMATION_PATTERNS := replace("""
specs/Agent-Browsers/Agent-Browser-Profiles.md
specs/Browser-Automation/**
milestones/2026-11-19-Cloud-Sessions.milestones.org
docs/archive/milestone-status/Cloud-Automation.md
""", "\n", ",")

# AgentHarborFS specs-only include patterns as a multiline string
REPOMIX_AGENTHARBORFS_SPECS_PATTERNS := replace("""
specs/AgentHarborFS/**
specs/FS-Snapshots/FS-Snapshots-Overview.md
specs/Schemas/agentharborfs-control.request.schema.json
specs/Schemas/agentharborfs-control.response.schema.json
""", "\n", ",")

# Create repomix bundle of AgentHarborFS-related specs only (no implementation code)
repomix-agentharborfs-specs *args:
    @echo "📦 Creating AgentHarborFS specs repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-AgentHarborFS-Specs.md \
        --style markdown \
        --header-text "AgentHarborFS Specifications and Related Documentation" \
        --include "{{REPOMIX_AGENTHARBORFS_SPECS_PATTERNS}}" \
        {{args}}

# Create a repomix snapshot of all AgentHarborFS-related files (specs and implementation)
repomix-agentharborfs *args:
    @echo "📦 Creating AgentHarborFS repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-AgentHarborFS.md \
        --style markdown \
        --header-text "AgentHarborFS Complete Implementation and Specification" \
        --include "{{REPOMIX_AGENTHARBORFS_PATTERNS}}" \
        {{args}}

# Create repomix bundle of AgentHarborFS interpose-specific files (core, proto, shim, server)
repomix-agentharborfs-interpose:
    @echo "📦 Creating AgentHarborFS interpose repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/AgentHarborFS-Interpose.md \
        --style markdown \
        --header-text "AgentHarborFS Interpose Implementation (Core, Proto, Shim, Server)" \
        --include "{{REPOMIX_AGENTHARBORFS_INTERPOSE_PATTERNS}}"

# Create repomix bundle of browser automation plans/specs
repomix-cloud-automation *args:
    @echo "📦 Creating Cloud/Browser Automation repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-Cloud-Automation.md \
        --style markdown \
        --header-text "Cloud & Browser Automation Specifications and Status" \
        --include "{{REPOMIX_CLOUD_AUTOMATION_PATTERNS}}" \
        {{args}}

# Computer Use & Browser Automation include patterns
REPOMIX_COMPUTER_USE_PATTERNS := replace("""
specs/Computer-Use/**
specs/Browser-Automation/**
specs/Agent-Browsers/Agent-Browser-Profiles.md
milestones/2026-11-19-Cloud-Sessions.milestones.org
docs/archive/milestone-status/Cloud-Automation.md
specs/Milestone-Files.md
specs/Executor-Enrollment.md
specs/Multi-OS-Testing.md
""", "\n", ",")

# Create repomix bundle of Computer Use and Browser Automation specs for expert review
repomix-computer-use *args:
    @echo "📦 Creating Computer Use & Browser Automation repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-Computer-Use.md \
        --style markdown \
        --header-text "Agent Harbor — Computer Use & Browser Automation Specifications" \
        --include "{{REPOMIX_COMPUTER_USE_PATTERNS}}" \
        {{args}}

# Record/Replay include patterns as a multiline string
REPOMIX_RECORD_REPLAY_PATTERNS := replace("""
specs/ah-agent-record.md
crates/ah-recorder/**
crates/ah-cli/src/agent/record.rs
crates/ah-cli/src/agent/replay.rs
""", "\n", ",")

# Create repomix bundle of all record/replay functionality (spec + implementation)
repomix-record-replay:
    @echo "📦 Creating Record/Replay repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-Record-Replay.md \
        --style markdown \
        --header-text "Agent Harbor Record/Replay - Complete Implementation and Specification" \
        --include "{{REPOMIX_RECORD_REPLAY_PATTERNS}}" \
        --ignore ".direnv/**"

# Create a repomix snapshot of the LLM API Proxy crate
repomix-llm-api-proxy *args:
    @echo "📦 Creating LLM API Proxy repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-LLM-API-Proxy.md \
        --style markdown \
        --header-text "LLM API Proxy - Complete Implementation and Specification" \
        --include "crates/llm-api-proxy/**,specs/Scenario-Format.md" \
        {{args}}

# Create repomix bundle of all FUSE adapter-related files (specs + implementation)
repomix-agentharborfs-fuse *args:
    @echo "📦 Creating AgentHarborFS FUSE adapter repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/AgentHarborFS-FUSE-Adapter.md \
        --style markdown \
        --header-text "AgentHarborFS FUSE Adapter: Complete Implementation and Specification" \
        --include "{{REPOMIX_AGENTHARBORFS_FUSE_PATTERNS}}" \
        {{args}}

# Run overlay tests with E2E enforcement verification
test-overlays:
    just build-overlay-tests
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo test -p sandbox-integration-tests --verbose

test-mock-agent-simple:
    cd tests/tools/mock-agent && python3 tests/test_agent_simple.py

# Run mock-agent integration tests
test-mock-agent-integration:
    cd tests/tools/mock-agent && python3 tests/test_agent_integration.py

# Replay mock-agent session recordings (shows menu)
replay-mock-agent-sessions:
    tests/tools/mock-agent/replay-recording.sh

# Record REAL session data for the WebUI task page's Storybook stand-ins
# (GUI activity feed, TUI terminal replay, RAW LLM traffic) by running scenario
# files through `ah agent record` with the real codex/claude CLI on the mock
# LLM. Uses the prebuilt `ah` and its `llm-api-proxy`; no cargo build, no
# provider credentials. Output: target/webui-recordings/manual/<name>/
# (webui/app/src/stories/fixtures/recorded/README.md). With no names, records every recordable scenario.
[doc('Record WebUI scenario recordings (the ah-recording plugin runs it on a cache miss): just record-webui-fixtures [name...]')]
record-webui-fixtures *names:
    scripts/record-webui-fixtures.sh {{names}}

[doc('Capture the TUI Agent Activity view from a recording for Storybook (WTA-AREQ15): just capture-tui-stories --ahr <session.ahr> --theme <name> --script <script.json> --out <capture.json>')]
capture-tui-stories *args:
    scripts/capture-tui-stories.sh {{args}}

# Replay the most recent mock-agent session recording
replay-last-mock-agent-session:
    tests/tools/mock-agent/replay-recording.sh --latest

# Clear all mock-agent session recordings
clear-mock-agent-recordings:
    rm -rf tests/tools/mock-agent/recordings/*.json

# Run ACP mock-agent demo (scenario overridable)
run-mock-agent-acp scenario="tests/scenarios/basic/acp_echo.yaml":
    ./tests/tools/mock-agent-acp/run.sh {{scenario}}

# Run Agent Activity TUI mock mode (driven by mock-agent transcript)
run-mock-agent-session scenario="tests/scenarios/realistic/acp_realistic_session.yaml":
    cargo run -p ah-tui --bin mock_agent_session -- --scenario {{scenario}}

# Paths go through {{target_dir}}: the devshell relocates CARGO_TARGET_DIR out
# of the worktree, so a literal `target/debug` finds nothing and the recipe
# exits 127. `build-mock-agent-acp-example` is a dependency rather than an
# inline `cargo build` because crates/mock-agent/tests/acp_smoke_cli.rs invokes
# this recipe from *inside* a nextest run — a nested cargo build there blocks
# on the package-cache lock the outer run already holds.

# Quick ACP client+agent smoke (non-interactive; feeds EOF to stdin)
run-mock-agent-acp-smoke: build-mock-agent-acp-example
    printf '' | "{{target_dir}}/debug/examples/acp_client" --scenario tests/scenarios/basic/acp_echo.yaml --prompt "smoke echo"
    printf '' | "{{target_dir}}/debug/examples/acp_client" --scenario tests/scenarios/session/acp_loadsession_meta.yaml --session-id ls-meta --prompt "load session smoke"

# Run network tests with E2E enforcement verification
test-networks:
    just build-network-tests
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo test -p sandbox-integration-tests --verbose

# Run debugging enforcement tests with E2E verification
test-debugging:
    just build-debugging-tests
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo test -p sandbox-integration-tests --verbose
    "{{root-dir}}/scripts/run-test-suite.sh" "{{target_dir}}/debug/debugging_test_orchestrator"

# Build VM enforcement test binaries (qemu_vm_tester, kvm_device_tester, vm_test_orchestrator)
build-vm-test-binaries:
    cargo build -p vm-enforcement --bin qemu_vm_tester --bin kvm_device_tester --bin vm_test_orchestrator

# Build all test binaries needed for VM enforcement tests
build-vm-tests: build-sbx-helper build-vm-test-binaries

# Run VM tests with E2E enforcement verification
test-vms:
    just build-vm-tests
    "{{root-dir}}/scripts/run-test-suite.sh" "{{target_dir}}/debug/vm_test_orchestrator"

# ==========================================
# macOS VM Testing (Multi-OS Fleet Infrastructure)
# ==========================================
# These targets support the M12-M15 milestones for macOS VM testing.
# Prerequisites:
#   - KVM support (/dev/kvm accessible)
#   - A pre-built macOS VM (from makeDarwinVM / M14)
#   - Running in the Nix dev shell

# Test macOS VM cached boot (M15)
# Verifies a pre-built macOS VM can boot from cached QCOW2 and respond to SSH
# Usage: just test-darwin-vm-cached-boot <vm-directory>
# Example: just test-darwin-vm-cached-boot $(nix build .#macos-ventura-vm --print-out-paths)
test-darwin-vm-cached-boot vm_dir:
    ./scripts/test-darwin-vm-cached-boot.sh "{{vm_dir}}"

# Run macOS VM cached boot test with debug output
# Provides verbose debug output for troubleshooting boot issues
test-darwin-vm-cached-boot-debug vm_dir:
    DEBUG=1 ./scripts/test-darwin-vm-cached-boot.sh "{{vm_dir}}"

# Build the macOS Ventura VM (M14 - takes 30-60 minutes)
# This builds a fully automated macOS VM with SSH enabled
# Note: Requires significant disk space and time
build-macos-ventura-vm:
    {{nix}} build .#macos-ventura-vm -L

# Build and test macOS VM in one command (CI integration)
# Builds the VM if not cached, then runs the boot test
test-macos-ventura-vm-full:
    @echo "============================================"
    @echo "Building macOS Ventura VM (may take 30-60 min)..."
    @echo "============================================"
    {{nix}} build .#macos-ventura-vm -L
    @echo ""
    @echo "============================================"
    @echo "Running cached boot test..."
    @echo "============================================"
    just test-darwin-vm-cached-boot $({{nix}} build .#macos-ventura-vm --print-out-paths --no-link)

# ==========================================
# Windows VM Testing (Multi-OS Fleet Infrastructure)
# ==========================================
# These targets support the M11 milestone for Windows VM YAML automation testing.
# Prerequisites:
#   - KVM support (/dev/kvm accessible)
#   - A pre-built Windows VM (from makeWindowsVM / M9)
#   - Running in the Nix dev shell
#   - sshpass installed (for password-based SSH)
#
# Note: Windows VMs require a user-provided Windows ISO during build.

# Test Windows VM cached boot (M11)
# Verifies a pre-built Windows VM can boot from cached QCOW2 and respond to SSH
# Also verifies VirtIO drivers and RDP are enabled
# Usage: just test-windows-vm-cached-boot <vm-directory>
# Example: just test-windows-vm-cached-boot /path/to/windows-11-vm
test-windows-vm-cached-boot vm_dir:
    ./scripts/test-windows-vm-cached-boot.sh "{{vm_dir}}"

# Run Windows VM cached boot test with debug output
# Provides verbose debug output for troubleshooting boot issues
test-windows-vm-cached-boot-debug vm_dir:
    DEBUG=1 ./scripts/test-windows-vm-cached-boot.sh "{{vm_dir}}"

# Build a Windows VM (M9 - requires user-provided Windows ISO)
# This builds a Windows VM with VirtIO drivers and autounattend.xml
# Note: You must set WINDOWS_ISO_PATH environment variable to your Windows ISO path
# Usage: WINDOWS_ISO_PATH=/path/to/windows.iso just build-windows-vm
build-windows-vm:
    @if [ -z "${WINDOWS_ISO_PATH:-}" ]; then \
        echo "ERROR: WINDOWS_ISO_PATH environment variable must be set"; \
        echo ""; \
        echo "Usage: WINDOWS_ISO_PATH=/path/to/windows.iso just build-windows-vm"; \
        echo ""; \
        echo "The Windows ISO can be downloaded from Microsoft:"; \
        echo "  https://www.microsoft.com/software-download/windows11"; \
        exit 1; \
    fi
    {{nix}} build .#windows-11-vm --arg windowsIsoPath "${WINDOWS_ISO_PATH}" -L

# Build container enforcement test binaries (podman_container_tester, container_resource_tester, docker_socket_tester, container_test_orchestrator)
build-container-test-binaries:
    cargo build -p container-enforcement --bin podman_container_tester --bin container_resource_tester --bin docker_socket_tester --bin container_test_orchestrator

# Build all test binaries needed for container enforcement tests
build-container-tests: build-sbx-helper build-container-test-binaries

# Run container tests with E2E enforcement verification
test-containers:
    just build-container-tests
    "{{root-dir}}/scripts/run-test-suite.sh" "{{target_dir}}/debug/container_test_orchestrator"

# Run simple mount test to verify CAP_SYS_ADMIN availability in user namespaces
# Not routed through scripts/run-test-suite.sh: `mount_test` is a one-shot host
# capability probe, not a test suite. It drives no tmux, starts no daemons and
# writes no build output, and its job is to answer quickly whether this host can
# run the debugging-enforcement suite at all -- which the runner's disk pre-flight
# would otherwise refuse to report on a low-disk host.
test-mount-capability:
    just build-debugging-test-binaries
    {{target_dir}}/debug/mount_test

regen-ansi-logo:
    chafa --format=symbols --view-size=80x50 assets/agent-harbor-logo.png | tee assets/agent-harbor-logo-80.ansi

# macOS FSKit E2E (requires SIP/AMFI disabled)
verify-macos-fskit-prereqs:
    bash scripts/verify-macos-fskit-prereqs.sh

e2e-fskit:
    bash scripts/e2e-fskit.sh

# macOS FSKit provisioning helpers (refer to Research doc)
install-agent-harbor-app:
    bash scripts/install-agent-harbor-app.sh

systemextensions-devmode-and-status:
    bash scripts/systemextensions-devmode-and-status.sh

register-fskit-extension:
    bash scripts/register-fskit-extension.sh

# Download macOS sandbox documentation
download-mac-sandbox-docs:
    {{nix}} run .#sosumi-docs-downloader -- fskit endpointsecurity -o resources

# Download a research note's cited papers into resources/papers/ (gitignored), verifying pinned hashes
download-research-papers manifest="docs/research/Evals/LLM-As-A-Judge.papers.json":
    bash scripts/download-research-papers.sh "{{manifest}}"

# Run a program with MITM proxy capturing all HTTP(S) traffic
# Usage: just mitm claude
#        just mitm curl https://api.anthropic.com/v1/models
mitm *args:
    ./scripts/with_mitmproxy.py {{args}}

# Manual third-party agent MITM smoke test.
# Usage: just test-mitm-agent claude
#        just test-mitm-agent claude mitmproxy-local
#        ORIGIN=1.2.3.4:443 ROUTE=api.anthropic.com=https://api.anthropic.com just test-mitm-agent claude ah
test-mitm-agent agent mode="ah":
    ./scripts/test_mitm_agent.py "{{agent}}" "{{mode}}"

# Manual Claude Code MITM smoke test.
test-mitm-claude mode="ah":
    just test-mitm-agent claude "{{mode}}"

# Manual Codex MITM smoke test.
test-mitm-codex mode="ah":
    just test-mitm-agent codex "{{mode}}"

# Manual OpenCode MITM smoke test.
test-mitm-opencode mode="ah":
    just test-mitm-agent opencode "{{mode}}"

# Manual Cursor Agent MITM smoke test.
test-mitm-cursor mode="ah":
    just test-mitm-agent cursor "{{mode}}"

# Manual Gemini CLI MITM smoke test.
test-mitm-gemini mode="ah":
    just test-mitm-agent gemini "{{mode}}"

# Manual Grok Build MITM smoke test.
test-mitm-grok mode="ah":
    just test-mitm-agent grok "{{mode}}"

# Manual AntiGravity MITM smoke test.
test-mitm-agy mode="ah":
    just test-mitm-agent agy "{{mode}}"

# Manual MiniMax Code MITM smoke test (needs a MiniMax login or Token Plan key).
test-mitm-minimax-code mode="ah":
    just test-mitm-agent minimax-code "{{mode}}"



# Manual Outbound Secret Shielding placeholder-format bake-off (needs a live model).
# Compares candidate placeholder formats (neutral [AH_TKN_<hex>] vs typed vs
# Unicode-delimited) for safety-filter refusal rate and placeholder-mangling
# (unrestored-fragment) rate against a real model. NOT run in CI; it is
# #[ignore]d and only does real work when AH_SHIELD_BAKEOFF_MODEL_URL is set.
# Usage:
#   AH_SHIELD_BAKEOFF_MODEL_URL=http://127.0.0.1:8000/v1/chat/completions \
#     AH_SHIELD_BAKEOFF_MODEL=my-model AH_SHIELD_BAKEOFF_API_KEY=sk-... \
#     just test-shield-bakeoff
test-shield-bakeoff:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo test -p llm-api-proxy --test shield_placeholder_bakeoff -- --ignored --nocapture

# Manual no-cost third-party agent credential reload probe.
# Usage: just probe-agent-credential-reload codex
#        just probe-agent-credential-reload codex 120 --auth-scenario chatgpt-subscription
#        just probe-agent-credential-reload cursor 120 --fault-status 500
#        just probe-agent-credential-reload amp
probe-agent-credential-reload agent timeout="90" *args:
    ./scripts/probe_agent_credential_reload.py "{{agent}}" --timeout "{{timeout}}" {{args}}

# List active and fail-closed credential reload probe targets.
probe-agent-credential-reload-list:
    ./scripts/probe_agent_credential_reload.py --list

# specs/3rd-Party-Agents/Credential-Switching-Measurement.md: the agent's own
# default configuration and native login file, HTTPS_PROXY routing to a
# fault-injecting backend, fake accounts, a temporary HOME, and a network
# namespace with only loopback.
# Usage: just probe-agent-credential-switch claude
#        just probe-agent-credential-switch claude --fault-status 401
#        just probe-agent-credential-switch codex --method programmatic --session app-server
#        just probe-agent-credential-switch grok --session interactive --fault-status 0
# Measure how one vanilla agent reacts to a credential switch mid-session.
probe-agent-credential-switch agent *args:
    cargo build -q -p llm-api-proxy --bin llm-api-proxy
    ./scripts/probe_agent_credential_switch.py run "{{agent}}" {{args}}

# `versions` is `pinned` (the whole rolling window in nix/agent-versions.nix)
# or a comma-separated list; the native-file switch with the required
# faults, skipping versions already recorded; the records go to
# agent-credential-switching/<agent>.jsonl. Run it for every version an
# agent upgrade adds; `check-agent-credential-switch-coverage` names the
# ones still missing.
# Usage: just probe-agent-credential-switch-versions claude 2.1.290,2.1.291
# Measure and record pinned versions of one agent.
probe-agent-credential-switch-versions agent versions="pinned" *args:
    cargo build -q -p llm-api-proxy --bin llm-api-proxy
    ./scripts/probe_agent_credential_switch.py matrix --agents "{{agent}}" --versions "{{versions}}" --only-missing {{args}}

# The re-run after an agent-version bump: every measurement the pinned
# versions lack, for every agent.
# Measure what the pinned versions of every agent still lack.
probe-agent-credential-switch-changed *args:
    cargo build -q -p llm-api-proxy --bin llm-api-proxy
    ./scripts/probe_agent_credential_switch.py matrix --only-missing {{args}}

# Second-session login, programmatic login and the agent's own UI, for the
# default pinned version of each agent (or of one).
# Usage: just probe-agent-credential-switch-methods claude
# Measure the switch methods other than the native-file rewrite.
probe-agent-credential-switch-methods agent="" *args:
    cargo build -q -p llm-api-proxy --bin llm-api-proxy
    ./scripts/probe_agent_credential_switch.py matrix {{ if agent != "" { "--agents " + agent } else { "" } }} --versions default --methods second-session-login,programmatic,ui-login {{args}}

# The tables are the source of each agent spec's credential-switching section.
# Print the stored measurements as per-version-range tables.
probe-agent-credential-switch-render agent="":
    ./scripts/probe_agent_credential_switch.py render {{ if agent != "" { "--agents " + agent } else { "" } }}

# Offline; parses nix/agent-versions.nix and agent-credential-switching/.
# Failing names the recipe that fixes it.
# Merge gate: every pinned agent version has its credential-switch measurements.
check-agent-credential-switch-coverage:
    python3 "{{root-dir}}/scripts/probe_agent_credential_switch.py" check-coverage

# Run all currently active credential reload probes.
probe-agent-credential-reload-all timeout="90" *args:
    for agent in codex claude qwen gemini opencode goose cursor copilot grok; do echo "==> ${agent}"; ./scripts/probe_agent_credential_reload.py "${agent}" --timeout "{{timeout}}" {{args}}; done

# Run transparent fault-status probes and summarize retry-vs-halt signals.
# Usage: just probe-agent-fault-matrix 60 --agent codex --fault-status 505
probe-agent-fault-matrix timeout="90" *args:
    ./scripts/probe_agent_fault_matrix.py --timeout "{{timeout}}" {{args}}

# RAR1 prompt-cache account-affinity probe through `llm-api-proxy
# raw-tls-mitm-launch` (A->A control, A->B cross-account header rewrite incl.
# the Authorization-only negative, same-org keys, wait-out and post-429 TTL
# survival, F8 client hold survival). Defaults to the deterministic multi-tenant
# simulator (CI mode, no network, no cost); real providers need
# `--mode real --provider anthropic|openai --model M --account ID=PROFILE.json
# --account-a ID [--account-b ID] [--same-org-account ID] --confirm-real-spend`.
# Usage: just probe-account-cache-affinity
#        just probe-account-cache-affinity --scenario control --scenario f8
probe-account-cache-affinity *args:
    {{CARGO_DEBUG_ENV}} cargo build {{CARGO_BUILD_JOBS}} -p llm-api-proxy -p ah-command-trace-shim
    ./scripts/probe_account_cache_affinity.py {{args}}

# Check for outdated dependencies
outdated:
    cargo outdated
    yarn outdated

# Synchronize Playwright package.json versions with Nix (run after 'nix flake update')
sync-playwright:
    ./scripts/sync-playwright-versions.sh || [ $? -eq 2 ]

# Synchronize Playwright versions and run yarn install (recommended after updates)
sync-playwright-install:
    ./scripts/sync-playwright-versions.sh --install || [ $? -eq 2 ]

# Launch browser with agent profile for manual login setup
# Usage: just launch-browser-profile zahary
#        just launch-browser-profile metacraft https://chatgpt.com
launch-browser-profile profile *args:
    npx tsx scripts/launch-profile-browser.ts --profile {{profile}} {{args}}

# Command Tracing include patterns as a multiline string
REPOMIX_COMMAND_TRACING_PATTERNS := replace("""
milestones/Command-Output-Capture.milestones.org
docs/archive/milestone-status/R9.md
specs/R9.md
crates/ah-command-trace-shim/**
crates/ah-command-trace-client/**
crates/ah-command-trace-proto/**
crates/ah-command-trace-e2e-tests/**
""", "\n", ",")

# Create repomix bundle of all command tracing functionality (specs + implementation)
repomix-command-tracing *args:
    @echo "📦 Creating Command Tracing repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-Command-Tracing.md \
        --style markdown \
        --header-text "Command Tracing - Complete Implementation and Specification" \
        --include "{{REPOMIX_COMMAND_TRACING_PATTERNS}}" \
        {{args}}

# Long-Horizon Task Execution include patterns
REPOMIX_LONG_HORIZON_PATTERNS := replace("""
README.md
specs/AGENTS.md
specs/Long-Horizon-Task-Execution.md
specs/Status-Files.md
specs/Agent-Time-Travel.md
specs/ah-agent-record.md
specs/Command-Execution-Tracing.md
specs/Browser-Automation/README.md
specs/REST-Service/API.md
specs/Code-Review-Agents/**
specs/Sandboxing/Agent-Harbor-Sandboxing-Strategies.md
specs/Multi-OS-Testing.md
specs/Prompt-Engineering.md
specs/Stuck-Commands-Diagnostics.status.md
specs/Manager-Agent.md
specs/Semantic-Index.md
specs/Agent-Memory.md
specs/Communication-Channels.md
specs/Voice-Channel.md
specs/Agent-Anti-Halting.md
specs/Implementation-Agent.md
specs/Spec-Writing.md
specs/Agent-Browsers/Agent-Browser-Profiles.md
specs/Glossary.md
specs/Long-Horizon-Loop-Driver.milestones.org
specs/ACP.md
specs/Local-Mode.md
""", "\n", ",")

# Create repomix bundle of long-horizon task execution specs
repomix-long-horizon *args:
    @echo "📦 Creating Long-Horizon Task Execution repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-Long-Horizon.md \
        --style markdown \
        --header-text "Long-Horizon Task Execution - Complete Specification Suite" \
        --include "{{REPOMIX_LONG_HORIZON_PATTERNS}}" \
        {{args}}

# Manager Agent include patterns
REPOMIX_MANAGER_AGENT_PATTERNS := replace("""
specs/Manager-Agent.md
specs/Semantic-Index.md
specs/Agent-Memory.md
specs/Communication-Channels.md
specs/Voice-Channel.md
specs/Glossary.md
specs/Long-Horizon-Task-Execution.md
""", "\n", ",")

# Create repomix bundle of manager agent specs
repomix-manager-agent *args:
    @echo "📦 Creating Manager Agent repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-Manager-Agent.md \
        --style markdown \
        --header-text "Manager Agent - Semantic Memory and Communication Specifications" \
        --include "{{REPOMIX_MANAGER_AGENT_PATTERNS}}" \
        {{args}}

# Sandbox specs include patterns (architecture docs for security review, no milestone files)
REPOMIX_SANDBOX_PATTERNS := replace("""
specs/Sandbox-Profiles.md
specs/Sandboxing/Agent-Harbor-Sandboxing-Strategies.md
specs/Sandboxing/Local-Sandboxing-on-Linux.md
specs/Sandboxing/Local-Sandboxing-on-macOS.md
specs/Sandboxing/Privileged-Daemon.md
specs/AgentHarborFS/AgentHarborFS.md
specs/AgentHarborFS/AgentHarborFS-Core.md
specs/AgentHarborFS/AgentHarborFS-Permissions.md
specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md
specs/AgentHarborFS/macOS-FS-Hooks.md
specs/AgentHarborFS/Windows-FS-Hooks.md
specs/AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md
""", "\n", ",")

# Create repomix bundle of sandbox-related specs
repomix-sandbox-specs *args:
    @echo "📦 Creating Sandbox specs repomix snapshot..."
    mkdir -p {{REPOMIX_OUT_DIR}}
    repomix \
        . \
        --output {{REPOMIX_OUT_DIR}}/Agent-Harbor-Sandbox-Specs.md \
        --style markdown \
        --header-text "Agent Harbor Sandboxing - Specifications" \
        --include "{{REPOMIX_SANDBOX_PATTERNS}}" \
        {{args}}

# Inspect AHR recording files
# Usage: just inspect-ahr <path/to/recording.ahr>
run-raw-acp-client-opencode:
    RAW_ACP_UPSTREAM_CMD="opencode-local acp" yarn tsx scripts/raw-acp-client.ts

run-raw-acp-client-goose:
    RAW_ACP_UPSTREAM_CMD="goose acp" yarn tsx scripts/raw-acp-client.ts

run-raw-acp-client-mock:
    RAW_ACP_UPSTREAM_CMD="mock-agent --scenario tests/scenarios/session/acp_round_trip.yaml" yarn tsx scripts/raw-acp-client.ts

run-raw-acp-client-opencode-cwd:
    RAW_ACP_UPSTREAM_CMD="opencode-local acp" RAW_ACP_CWD="../acp" yarn tsx scripts/raw-acp-client.ts

inspect-ahr *args:
    @cargo run --quiet --bin ah -- session-file inspect-ahr {{args}}

# Run Proof-of-Concept usage limits verification scripts
# Shows current usage limits for AI coding assistants (Claude, Codex, Cursor, Replit)
poc-show-usage-limits:
    @python PoC/agent-limits/claude_usage_verifier.py
    @python PoC/agent-limits/codex_usage_verifier.py
    @CURSOR_AUTH_TOKEN="$(cat PoC/agent-limits/cursor_token.txt 2>/dev/null || echo '')" python PoC/agent-limits/cursor_usage_verifier.py
    @python PoC/agent-limits/replit_usage_verifier.py

# Launch minimal raw ACP console client (uses @agentclientprotocol/sdk)
run-raw-acp-client:
    yarn tsx scripts/raw-acp-client.ts

# =============================================================================
# AI Agent Benchmark Evaluation Targets
# =============================================================================
#
# These targets support running AI coding agent benchmarks (SWE-bench,
# Terminal-Bench, Commit0, etc.) using Agent Harbor's sandboxed execution.
#
# Benchmark repositories are vendored as git submodules in vendor/evals/
# Submodules are auto-initialized by .envrc via `git submodule update --init --recursive`

# Base directory for eval virtual environments (one per benchmark to avoid conflicts)
EVALS_VENV_DIR := justfile_directory() / ".venv-evals"

# Benchmark repository paths (vendored as submodules)
EVALS_VENDOR_DIR := justfile_directory() / "vendor" / "evals"
SWE_BENCH_DIR := EVALS_VENDOR_DIR / "swe-bench"
TERMINAL_BENCH_DIR := EVALS_VENDOR_DIR / "terminal-bench"
COMMIT0_DIR := EVALS_VENDOR_DIR / "commit0"
SWE_BENCH_PRO_DIR := EVALS_VENDOR_DIR / "swe-bench-pro"
HARBOR_DIR := EVALS_VENDOR_DIR / "harbor"

# Per-benchmark venv paths
VENV_SWE_BENCH := EVALS_VENV_DIR / "swe-bench"
VENV_TERMINAL_BENCH := EVALS_VENV_DIR / "terminal-bench"
VENV_COMMIT0 := EVALS_VENV_DIR / "commit0"
VENV_HARBOR := EVALS_VENV_DIR / "harbor"

# LD_LIBRARY_PATH setup for pip packages with native extensions (numpy, pyarrow, etc.)
# This ensures libstdc++.so.6 is available on NixOS even if direnv hasn't been reloaded.
# `just` evaluates every top-level assignment before it runs ANY recipe, so this
# backtick must not fail where there is no C++ compiler: it is empty there. A CI
# runner without c++ (gpu-server-001) otherwise failed every recipe, the release
# fleet-name scan included (dry run 49976735281; tests/runner_tool_fallbacks_contract.py).
EVALS_LD_LIBRARY_PATH := if os_family() == "windows" { "" } else if os() == "macos" { "" } else { `if command -v c++ >/dev/null 2>&1; then dirname "$(c++ --print-file-name=libstdc++.so.6)"; fi` }

# Helper to run Python with proper LD_LIBRARY_PATH for native extensions
[private]
evals-python venv *args:
    LD_LIBRARY_PATH="{{EVALS_LD_LIBRARY_PATH}}:${LD_LIBRARY_PATH:-}" {{venv}}/bin/python {{args}}

# Helper to create a venv if it doesn't exist
[private]
evals-venv-create-at path:
    @if [ ! -f "{{path}}/bin/pip" ]; then \
        echo "Creating virtual environment at {{path}}..."; \
        rm -rf {{path}}; \
        python3 -m venv {{path}}; \
        echo "✅ Virtual environment created"; \
    else \
        echo "Virtual environment already exists at {{path}}"; \
    fi

# Install all benchmark dependencies (each in its own venv to avoid conflicts)
evals-install-deps: evals-install-swe-bench evals-install-terminal-bench evals-install-commit0 evals-install-harbor
    @echo ""
    @echo "✅ All benchmark packages installed to separate venvs in {{EVALS_VENV_DIR}}/"
    @echo "   SWE-bench:       {{VENV_SWE_BENCH}}"
    @echo "   Terminal-Bench:  {{VENV_TERMINAL_BENCH}}"
    @echo "   Commit0:         {{VENV_COMMIT0}}"
    @echo "   Harbor:          {{VENV_HARBOR}}"
    @echo ""
    @echo "Note: SWE-bench Pro uses scripts directly (no pip package)"

# Install SWE-bench in its own venv
evals-install-swe-bench: (evals-venv-create-at VENV_SWE_BENCH)
    @echo "Installing SWE-bench..."
    {{VENV_SWE_BENCH}}/bin/pip install -e {{SWE_BENCH_DIR}}

# Install Terminal-Bench in its own venv (from PyPI - editable mode fails on NixOS due to uv_build backend)
evals-install-terminal-bench: (evals-venv-create-at VENV_TERMINAL_BENCH)
    @echo "Installing Terminal-Bench from PyPI..."
    {{VENV_TERMINAL_BENCH}}/bin/pip install terminal-bench

# Install Commit0 in its own venv
evals-install-commit0: (evals-venv-create-at VENV_COMMIT0)
    @echo "Installing Commit0..."
    {{VENV_COMMIT0}}/bin/pip install -e {{COMMIT0_DIR}}

# Install Harbor framework in its own venv (from PyPI - editable mode fails on NixOS due to uv_build backend)
evals-install-harbor: (evals-venv-create-at VENV_HARBOR)
    @echo "Installing Harbor from PyPI..."
    {{VENV_HARBOR}}/bin/pip install harbor

# List available benchmarks (uses SWE-bench venv which has all common deps)
evals-list:
    just evals-python {{VENV_SWE_BENCH}} ./scripts/run-evals.py --list-benchmarks

# List available tests for a benchmark
# Usage: just evals-list-tests swe-bench [--filter django] [--limit 100]
evals-list-tests benchmark *args:
    just evals-python {{VENV_SWE_BENCH}} ./scripts/run-evals.py --benchmark {{benchmark}} --list-tests {{args}}

# Run benchmark evaluation (main entry point)
# Usage: just evals-run --benchmark swe-bench --test sympy__sympy-20590 --agent claude
evals-run *args:
    just evals-python {{VENV_SWE_BENCH}} ./scripts/run-evals.py {{args}}

# Run SWE-bench evaluation with specific test
# Usage: just evals-swe-bench sympy__sympy-20590 [--agent claude] [--model sonnet]
evals-swe-bench test *args:
    just evals-python {{VENV_SWE_BENCH}} ./scripts/run-evals.py --benchmark swe-bench --test {{test}} {{args}}

# Run SWE-bench Verified evaluation
# Usage: just evals-swe-bench-verified django__django-16379 [--agent claude]
evals-swe-bench-verified test *args:
    just evals-python {{VENV_SWE_BENCH}} ./scripts/run-evals.py --benchmark swe-bench-verified --test {{test}} {{args}}

# Run Terminal-Bench evaluation
# Usage: just evals-terminal-bench [--test task_name] [--agent claude]
evals-terminal-bench *args:
    just evals-python {{VENV_TERMINAL_BENCH}} ./scripts/run-evals.py --benchmark terminal-bench {{args}}

# Run Commit0 evaluation
# Usage: just evals-commit0 [--test library_name] [--agent claude]
evals-commit0 *args:
    just evals-python {{VENV_COMMIT0}} ./scripts/run-evals.py --benchmark commit0 {{args}}

# Run SWE-bench Pro evaluation (uses SWE-bench venv - similar dependencies)
# Usage: just evals-swe-bench-pro test_id [--agent claude]
evals-swe-bench-pro test *args:
    just evals-python {{VENV_SWE_BENCH}} ./scripts/run-evals.py --benchmark swe-bench-pro --test {{test}} {{args}}

# Dry-run: Show what commands would be executed
# Usage: just evals-dry-run --benchmark swe-bench --test sympy__sympy-20590 --agent claude
evals-dry-run *args:
    just evals-python {{VENV_SWE_BENCH}} ./scripts/run-evals.py --dry-run {{args}}

# Run evaluation using ah task (creates branch, tracks progress)
# Usage: just evals-task --benchmark swe-bench --test sympy__sympy-20590 --agent claude
evals-task *args:
    just evals-python {{VENV_SWE_BENCH}} ./scripts/run-evals.py --use-ah-task {{args}}

# =============================================================================
# Local Flake Input Overrides
# =============================================================================
#
# These targets help configure local development with vendor submodules.
# They modify .env to override flake inputs with local paths.
#
# After running these targets, use `direnv reload` to apply changes.

# Enable local goose development (use vendor/goose submodule instead of GitHub)
flake-use-local-goose:
    ./scripts/flake-override.sh goose 'git+file:./vendor/goose'

# Enable local opencode development (use vendor/opencode submodule instead of GitHub)
flake-use-local-opencode:
    ./scripts/flake-override.sh opencode 'git+file:./vendor/opencode'

# Enable both local goose and opencode development
flake-use-local-all:
    ./scripts/flake-override.sh goose 'git+file:./vendor/goose' opencode 'git+file:./vendor/opencode'

# Clear all local flake input overrides (use upstream GitHub refs)
flake-use-upstream:
    ./scripts/flake-override.sh --clear

# Show current flake input overrides
flake-show-overrides:
    ./scripts/flake-override.sh --show

# Sync goose flake input rev with current vendor/goose submodule HEAD
# Use this after updating the goose submodule to update flake.nix
flake-sync-goose-rev:
    ./scripts/sync-flake-rev.sh goose vendor/goose

# Sync opencode flake input rev with current vendor/opencode submodule HEAD
flake-sync-opencode-rev:
    ./scripts/sync-flake-rev.sh opencode vendor/opencode

# =============================================================================
# Vendor Dependencies
# =============================================================================
#
# These targets manage vendored dependencies that were previously tracked as
# git submodules. The submodules were purged in commit 717d09a2, and the
# repository information is preserved in .repo-manifest.xml.
#
# Uses Google's repo tool with --standalone-manifest to sync from the local
# manifest file without requiring a remote manifest repository.

# Sync all vendored dependencies by cloning from GitHub
# This clones all repositories to their correct paths at pinned revisions.
# Note: This will overwrite any local changes in vendor directories.
sync-vendor-deps:
    [[ -d .repo ]] || repo init --standalone-manifest --manifest-url="file://$(pwd)/.repo-manifest.xml" --no-repo-verify
    repo sync -j4 || true
    repo forall -c 'git fetch github $REPO_RREV 2>/dev/null; git checkout $REPO_RREV 2>/dev/null' || true

# Clean all vendored dependency directories
# Removes vendor/*, resources/acp-specs, and .repo directories.
# Run sync-vendor-deps after this to re-clone everything.
clean-vendor-deps:
    rm -rf .repo
    rm -rf vendor/codex vendor/codex-acp vendor/goose vendor/opencode
    rm -rf vendor/tui-textarea vendor/vt100 vendor/fuser
    rm -rf vendor/evals
    rm -rf resources/acp-specs

# =============================================================================
# Test Catalog (cargo-test-catalog)
# =============================================================================
#
# These targets integrate the cargo-test-catalog tool into the development
# workflow. The test catalog enables structured test discovery, filtering,
# and documentation linting.

# Lint test documentation for best practices and consistency
# Checks tests for common issues such as missing documentation (R001),
# missing summary lines (R002), invalid tag slugs (R003), duplicate tags (R004).
# Exit code 0 = no violations, 1 = violations found, 2 = tool error.
lint-test-catalog:
    cargo run -p cargo-test-catalog -- lint

# List all tests in the catalog with optional filtering
# Usage: just list-test-catalog [--tag smoke] [--format json]
list-test-catalog *args:
    cargo run -p cargo-test-catalog -- list {{args}}

# Export the test catalog (JSON format by default, or text with --format text)
# Usage: just export-test-catalog [--out catalog.json] [--format json|text] [--tag smoke]
export-test-catalog *args:
    cargo run -p cargo-test-catalog -- export {{args}}

# Export the test catalog to plain text (one test per line)
# Usage: just export-test-catalog-text [--out tests.txt] [--tag smoke]
export-test-catalog-text *args:
    cargo run -p cargo-test-catalog -- export --format text {{args}}

# Display statistics about the test suite (human-readable format)
# Shows total tests, documented/undocumented counts, tests by crate, and tests by tag.
# Usage: just stats-test-catalog [--discovery source|rustdoc|auto]
stats-test-catalog *args:
    cargo run -p cargo-test-catalog -- stats {{args}}

# Display statistics about the test suite in JSON format (useful for CI dashboards)
# Usage: just stats-test-catalog-json [--discovery source|rustdoc|auto]
stats-test-catalog-json *args:
    cargo run -p cargo-test-catalog -- stats --format json {{args}}

# ============================================================================
# REST Server Targets
# ============================================================================

# Start REST server in test mode (restricted to test filesystem)
#
# This starts the REST server with the test configuration that restricts
# workspace paths to /AH_test_zfs/ and /tmp/. This is a safety measure
# to prevent accidental damage to production filesystems during testing.
#
# The server binds to http://127.0.0.1:8080 with ACP gateway on :8081.
start-rest-server-test:
    cargo run -p ah-rest-server --bin ah-rest-server -- --config configs/rest-server-test.toml

# ============================================================================
# PostgreSQL Development Environment
# ============================================================================
# These targets manage a local PostgreSQL instance for multi-tenant development.
# Each git worktree gets its own isolated database to prevent migration conflicts.

# Start PostgreSQL and other development services
# The database is isolated per git worktree to prevent schema conflicts.
dev-services-start:
    @echo "Setting up PostgreSQL development environment..."
    @source ./scripts/dev-postgres-setup.sh && \
        process-compose -f process-compose.dev.yaml up -D -U
    @echo "Development services started. Use 'just dev-services-logs' to view logs."

# Stop PostgreSQL and other development services
dev-services-stop:
    @source ./scripts/dev-postgres-setup.sh && \
        process-compose down -U
    @echo "Development services stopped."

# View development services logs
dev-services-logs:
    @source ./scripts/dev-postgres-setup.sh && \
        process-compose process logs -U -N default -f

# Show development services status
dev-services-status:
    @source ./scripts/dev-postgres-setup.sh && \
        process-compose list -U

# Print the PostgreSQL connection URL for this worktree
dev-postgres-url:
    @source ./scripts/dev-postgres-setup.sh && \
        echo "$AH_DEV_DATABASE_URL"

# Connect to the development PostgreSQL database with psql
dev-psql:
    @source ./scripts/dev-postgres-setup.sh && \
        psql -h "$AH_DEV_PGHOST" -p "$AH_DEV_PGPORT" -d agent_harbor

# NOTE ON THE NAME of the recipe below: it does NOT boot the real-hosted
# platform cell, despite `multi-tenant`. `configs/rest-server-test.toml` sets
# neither `[platform] enabled` nor `[server] deployment_mode`, so
# `ServerConfig::is_real_hosted` (crates/ah-rest-server/src/config.rs:1021-1025)
# is false and the server takes the single-user/OSS branch at
# crates/ah-rest-server/src/server.rs:272 -- `hosted_boot` never runs and the
# third-party interlock is never armed. The `DATABASE_URL` it exports is itself
# forbidden in a real-hosted serving process. For the hosted surface use the
# `*-hosted-local` recipes below.

# Run the REST server in multi-tenant mode with local PostgreSQL (NOT real-hosted)
start-rest-server-multi-tenant:
    @source ./scripts/dev-postgres-setup.sh && \
        DATABASE_URL="$AH_DEV_DATABASE_URL" \
        cargo run -p ah-rest-server --bin ah-rest-server -- \
            --config configs/rest-server-test.toml

# ----------------------------------------------------------------------------
# Local REAL-HOSTED bring-up (TPWI M29 Phase A1)
# ----------------------------------------------------------------------------
# The only path in this repository that reaches `boot_real_hosted_cell`
# (crates/ah-rest-server/src/server.rs:273) from a checked-in configuration, and
# therefore the only one under which the third-party runtime interlock is armed
# and its `third_party_posture` line is logged. Three recipes, in order:
#
#   just hosted-local-bootstrap   # prepare the database (idempotent, once)
#   just start-rest-server-hosted-local
#   just smoke-hosted-local       # assert, from the running processes
#
# The bootstrap is separate from the serve step because the real-hosted serving
# path is serving-only by construction: `PreparedHostedServingParams` cannot
# carry a migration URL, and the serving process refuses to start if a migration
# credential is even VISIBLE in its environment. Something other than the server
# has to migrate, and that something is the one-shot `ah-migrate-hosted`.

# Prepare the worktree's dev PostgreSQL for a real-hosted boot (idempotent)
hosted-local-bootstrap:
    @just dev-services-start
    @bash "{{root-dir}}/scripts/hosted-local-bootstrap.sh"

# Run the REST server on the REAL-HOSTED surface against the dev PostgreSQL
start-rest-server-hosted-local:
    @bash "{{root-dir}}/scripts/hosted-local-serve.sh"

# The check asserts three things, and the verdict is their AND: Postgres answers
# a query, the server answers on its bind address, and the running process logged
# a `third_party_posture` line naming the refusal. Defaults to `--expect-up`;
# pass `--expect-down` for the negative control, or use the recipe below to run
# both arms in one command.

# Smoke-check the local real-hosted bring-up from the running processes
[positional-arguments]
smoke-hosted-local *args:
    @bash "{{root-dir}}/scripts/hosted-local-smoke.sh" "$@"

# This is the recipe to run when reporting a green. The down arm stops the dev
# services and requires the check to REPORT the stack as not up; the up arm then
# restarts them, re-converges the database and requires a pass. A smoke check
# only ever observed in its passing arm cannot be distinguished from one that
# asserts nothing, which is precisely the artefact this phase exists to refuse.
#
# It leaves the services RUNNING, because the up arm is last. Stop them with
# `just dev-services-stop`.

# The local real-hosted smoke check AND its negative control, in one command
smoke-hosted-local-with-negative-control:
    @echo "=== negative control: dev services DOWN, the check must report NOT up ==="
    @just dev-services-stop || true
    @bash "{{root-dir}}/scripts/hosted-local-smoke.sh" --expect-down
    @echo ""
    @echo "=== positive arm: dev services UP, the check must report UP ==="
    @just hosted-local-bootstrap
    @bash "{{root-dir}}/scripts/hosted-local-smoke.sh" --expect-up

# The hosted-local smoke check asserts a `tracing::info!` line, so it must force
# the log level of the server it launches instead of inheriting the caller's; the
# serve script must NOT, so an operator running it in the foreground keeps their
# own RUST_LOG. Proves itself by mutation on every run.
test-hosted-local-smoke-log-level-contract:
    @python3 -I "{{root-dir}}/tests/hosted_local_smoke_log_level_contract.py"

# ----------------------------------------------------------------------------
# Local TPWI THIRD-PARTY lane (TPWI M30 D5)
# ----------------------------------------------------------------------------
# The three third-party ingresses M30 D2 declared, serving the contract rows
# D2b mounted, on the three `.test` origins D4's retarget produces, behind the
# workspace's one development TLS edge. Three recipes, in the order the
# hosted-local bring-up above establishes:
#
#   just start-tpwi-local-lane                        # foreground, Ctrl-C to stop
#   just smoke-tpwi-local-lane                        # assert, from the running processes
#   just smoke-tpwi-local-lane-with-negative-control  # both arms, one command
#
# WHAT IS NOT IN THIS REPOSITORY. These recipes start three PLAIN-HTTP
# listeners on loopback. They do not terminate TLS, hold a certificate or own
# a hostname: `infra`'s `edge` activity fronts `agent-harbor.test`,
# `embed.agent-harbor.test` and `callback.agent-harbor.test` on one listener
# with one wildcard leaf, and proxies each to the port
# `scripts/tpwi-local-lane-env.sh` declares here. Bring it up from the infra
# checkout with `REPRO_ENVIRONMENT=development repro up --activity edge`; that
# repository's `tests/unit/test-dev-edge-route-table.sh` asserts its committed
# route table against this repository's port declaration, and its
# `tests/integration-real/dev-edge-routes-what-it-declares.sh` asserts, against
# the real nginx and the real certificates, which backend each hostname
# reaches.
#
# WHY THE BUILD CARRIES A FEATURE. The three `serve_*` entry points classify
# the origin they are handed against `PLATFORM_ORIGINS`, and a DEFAULT platform
# build compiles the PRODUCTION origin constants -- so a bind would be accepted
# and a developer's loopback would be serving `agent-harbor.com`. D4's
# `dev-origin-retarget` feature is what makes those constants `.test` names
# (M30 Decision 2 option A, ruled 2026-11-14), the lane refuses to serve
# without it before opening any socket, and the serving script passes it.

# Run the three third-party ingresses behind the shared dev TLS edge
start-tpwi-local-lane:
    @bash "{{root-dir}}/scripts/tpwi-local-lane-serve.sh"

# The check asserts that each of the three listeners answers, that a declared
# contract row on each is answered by its own HANDLER rather than by the router
# (not 404, not 405, each paired with an undeclared path that must be 404), and
# that the embed document is 200 for the registered client and 404 for an
# unregistered one. Defaults to `--expect-up`; pass `--expect-down` for the
# negative control, or use the recipe below to run both arms in one command.

# Smoke-check the local third-party lane from the running processes
[positional-arguments]
smoke-tpwi-local-lane *args:
    @bash "{{root-dir}}/scripts/tpwi-local-lane-smoke.sh" "$@"

# This is the recipe to run when reporting a green. The down arm requires the
# check to REPORT the three ports as unserved; the up arm then starts the lane
# and requires a pass. A smoke check only ever observed in its passing arm
# cannot be distinguished from one that asserts nothing.
#
# The down arm runs FIRST and is also the collision check: if something is
# already listening on the three ports, it fails there and names them, rather
# than letting the up arm pass against someone else's lane.

# The local third-party lane smoke check AND its negative control, in one command
smoke-tpwi-local-lane-with-negative-control:
    @echo "=== negative control: the lane is DOWN, the check must report it unserved ==="
    @bash "{{root-dir}}/scripts/tpwi-local-lane-smoke.sh" --expect-down
    @echo ""
    @echo "=== positive arm: the lane is started here, the check must pass ==="
    @bash "{{root-dir}}/scripts/tpwi-local-lane-smoke.sh" --expect-up

# TPWI M30's browser row: a REAL Chromium completes a relay WebSocket upgrade
# against the running local lane, through the workspace's real development TLS
# edge, with the chain verified against the org development root CA — no
# `--ignore-certificate-errors` and no `ignoreHTTPSErrors`.
#
# What the row adds over `smoke-tpwi-local-lane`, whose probes are loopback over
# plain HTTP: the `Origin` the relay contract compares for exact equality is a
# header a browser GENERATES and a page cannot choose, the 101 has to survive
# nginx's upgrade proxying, and `ConnectInfo<SocketAddr>` has to reach the
# handler (`admit` refuses an unknown peer before anything else). One positive
# arm and FOUR negative controls — a wrong path, no subprotocol offered, and the
# canonical and callback origins — all in the one test, because a lone "the
# socket opened" is satisfied by a permissive proxy.
#
# TWO SERVICES MUST ALREADY BE UP, and the test FAILS (never skips) naming the
# command for each:
#
#   (cd ../../infra && REPRO_ENVIRONMENT=development repro up --activity edge)
#   just start-tpwi-local-lane
#
# The edge comes from the infra checkout because nginx is not in this
# repository's dev shell. The lane must be the committed recipe's build: it
# carries `--features dev-origin-retarget`, without which the binary refuses to
# serve before opening any socket.
#
# THE EDGE COMMAND ABOVE DID NOT WORK ON gpu-server-002 ON 2026-11-27, and the
# workaround is recorded here because the next reader will hit it. `repro up
# --activity edge` never gets past `preparing the environment`: its
# provider-compile action spins in user space indefinitely (three invocations
# observed, two of them 6.5 and 6.2 CPU-hours deep, 8 voluntary context
# switches in seven hours, no artifact written). Filed as
# `reprobuild-pm/issues/2026-11-27-the-dev-env-provider-compile-spins-in-user-space-forever-so-repro-up-never-starts-its-activity.md`.
# Until that is fixed, start the edge from the PACKAGED launcher with the route
# members taken out of the dev-env artifact a previous run produced -- which is
# what infra's own `tests/integration-real/dev-edge-routes-what-it-declares.sh`
# does, so the members are reprobuild's and not hand-typed:
#
#   cd ../../infra
#   EDGE=$(nix build --no-link --print-out-paths "path:$PWD#dev-edge")
#   mapfile -t M < <(strings .repro/dev-env/edge/dev-env.rbde \
#     | grep -o 'scripts/dev-edge.sh.*' | head -1 | sed 's/^.*--routes//' \
#     | sed 's/--[a-z].*$//' | sed 's/\(vhost|\|route|\)/\n&/g' \
#     | grep -E '^(vhost|route)\|')
#   mkdir -p /tmp/edge/edge-session /tmp/edge/state && cd /tmp/edge
#   DEV_EDGE_STATE_HOME=/tmp/edge/state "$EDGE/bin/dev-edge" \
#     --identity com.metacraft-labs.dev-edge --environment development \
#     --https-port 8443 --cert-root /etc/mcl-dev-certs \
#     --session-dir edge-session --routes "${M[@]}"
#
# It is a workaround and depends on an artifact a previous partially-successful
# run left behind, so it is not available from a clean `.repro`.
test-tpwi-m30-browser-relay-upgrade:
    #!/usr/bin/env bash
    set -euo pipefail
    cd "{{root-dir}}/webui/e2e-tests"
    "{{root-dir}}/scripts/xvfb-run-test.sh" \
        node ../../node_modules/playwright/cli.js test --config=tpwi-m30/playwright.config.ts

# ----------------------------------------------------------------------------
# TPWI M29 Phase C1: a scenario task end to end, nothing mocked but the LLM
# ----------------------------------------------------------------------------
# `tests/e2e-tests/acp-client-runs-scenario/tests/scenario_task_only_llm_mocked_m29.rs`
# drives an AcpScenarioPlaybackAgent scenario through the production REST server
# against REAL PostgreSQL — a per-run database carrying the platform's
# forced-RLS security layer, served under the production signed org context —
# with `llm-api-proxy test-server` as the only mock, and asserts that the
# scenario's real `writeFile` steps left real
# artifacts on a real filesystem. Every arm is in the one target, so this single
# command runs the positive arm AND its negative control (the same stack driven
# by the scenario that withholds the artifact-producing steps, required to
# report them absent) AND the tripwire on the fail-closed org-context guard the
# first two satisfy. A smoke check only ever observed in its passing arm cannot
# be distinguished from one that asserts nothing.
#
# The serving login is the cluster's migration-capable identity and NOT the
# restricted request role, so this recipe establishes nothing about forced-RLS
# read scoping. That is a measured product constraint — no single non-superuser
# login can serve a deployment that also runs the session — recorded in the
# test's module header and filed as
# `issues/2026-10-31-a-postgresql-deployment-outside-the-hosted-plane-cannot-serve-under-a-least-privilege-login.org`.
# The restricted-role readings live in
# `crates/ah-rest-server/tests/{hosted_rls_boot,draft_store_request_role_pg,hosted_boot_pg}.rs`.
#
# Three things this recipe does that a bare `cargo nextest run` would not:
#
#  - `with-ephemeral-postgres.sh` exports a superuser `DATABASE_URL`. The test
#    REFUSES to run without one rather than skipping: C1's subject is the real
#    database, so a skip would be indistinguishable from a pass. It needs a
#    SUPERUSER URL because the designated migrator creates the platform's
#    schemas and roles. It provisions its own database inside that cluster and
#    releases both the database and the cluster-global roles through
#    `ah_platform_api::test_support::HostedFixture`'s `Drop` guard.
#  - the two binaries the stack spawns are built first. `mock-agent` is the
#    AcpScenarioPlaybackAgent itself and `llm-api-proxy` is the one permitted
#    mock; the test fails rather than skips when either is missing, so building
#    them here is what makes a run possible, not merely faster.
#  - `--test scenario_task_only_llm_mocked_m29` narrows the build to this ONE
#    test target. `cargo nextest run -p acp-client-runs-scenario` compiles all
#    ~110 of this package's test binaries to run four of them — the same trap
#    the durable-HA recipe below documents.

# TPWI M29 C1: the scenario task against real Postgres, AND its negative control
test-tpwi-m29-c1: clean-ci-skipped-tests
    {{CARGO_DEBUG_ENV}} cargo build -p mock-agent --bin mock-agent
    {{CARGO_DEBUG_ENV}} cargo build -p llm-api-proxy --bin llm-api-proxy
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p acp-client-runs-scenario --test scenario_task_only_llm_mocked_m29 --profile single'

# ----------------------------------------------------------------------------
# TPWI M29 C2: a session through the real relay
# ----------------------------------------------------------------------------
# Drives C1's vehicle — the production REST server on a per-run PostgreSQL
# database carrying the platform's security layer, real tools on a real
# filesystem — at the **API** LLM boundary rather than C1's agent boundary: the
# real `opencode-local acp` process issues real HTTP requests and
# `llm-api-proxy test-server` answers them from the scenario file. The facts of
# that real exchange are then carried through a real relay attach and a real
# relay frame: `RelaySessionSupervisor::attach` and `accept_frame`, which are
# the production entry points `Plane::exercise` declares for the two
# already-`Covered` planes `relay_attach` and `relay_frames`.
#
# The figure that separates this recipe from `test-tpwi-m29-c1` is
# `llm_request_records`. C1 asserts it is ZERO in every arm, because a playback
# agent displaces the LLM at the agent boundary and the endpoint has nothing
# left to serve; C2's vehicle arm asserts it is NON-ZERO, because the plan's
# Phase C preamble requires this row's relay frames to originate from a real
# request/response exchange. Both readings are in this one command: arm 2 drives
# the identical stack and the identical scenario file with the
# AcpScenarioPlaybackAgent and requires the zero, so the non-zero figure is
# discriminated rather than merely observed. Arms 3 and 4 are the controls for
# the attach and the frame — a foreign key is refused, and a body changed after
# signing is refused — so a green cannot be reported for a relay that admits
# anything.
#
# Four things this recipe does that a bare `cargo nextest run` would not:
#
#  - `with-ephemeral-postgres.sh` exports a SUPERUSER `DATABASE_URL`. The test
#    REFUSES to run without one rather than skipping, for C1's reason: a skip is
#    indistinguishable from a pass. The designated migrator needs a superuser to
#    create the platform's schemas and roles; the test provisions its own
#    database inside that cluster and releases both the database and the
#    cluster-global roles through `HostedFixture`'s `Drop` guard.
#  - the two workspace binaries the stack spawns are built first: `llm-api-proxy`
#    (the one permitted mock) and `mock-agent` (the AcpScenarioPlaybackAgent arm
#    2 drives). The test fails rather than skips when either is missing.
#  - the real agent, `opencode-local`, comes from the dev shell rather than from
#    this recipe — it is not a workspace binary. A MISSING `opencode-local`
#    fails the run; only the runner's own CPU-compatibility pre-flight
#    (`AH_TEST_OPENCODE_INCOMPATIBLE`, set by `run-test-suite.sh`) produces a
#    tracked skip, because that is the one condition no assertion can fix.
#  - `--test scenario_session_through_the_real_relay_m29` narrows the build to
#    this ONE target instead of this package's ~110 test binaries.
test-tpwi-m29-c2: clean-ci-skipped-tests
    {{CARGO_DEBUG_ENV}} cargo build -p mock-agent --bin mock-agent
    {{CARGO_DEBUG_ENV}} cargo build -p llm-api-proxy --bin llm-api-proxy
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p acp-client-runs-scenario --test scenario_session_through_the_real_relay_m29 --profile single'

# ----------------------------------------------------------------------------
# TPWI M29 C3: the embed SDK on our own origin
# ----------------------------------------------------------------------------
# The only Phase C row that is not a Rust harness run: its subject is the
# browser. `@agent-harbor/embed` and `@agent-harbor/embed-protocol` are loaded
# from their SHIPPED `dist/` into a real Chromium, in a page served over TLS
# from `https://ide.codetracer.test`, and every vector in
# `js-libs/embed-protocol/src/generated/manifest-vectors.ts` is run through the
# manifest parser IN THE PAGE. The page is handed `{ id, input }` only; the
# expected outcomes stay on the Node side.
#
# Three things this recipe does that `yarn ... run test` would not:
#
#  - it BUILDS both packages first, in dependency order. `embed` resolves
#    `embed-protocol` through its `dist/`, and the test refuses a `dist/` older
#    than its own `src/` — the row's subject is the *shipped* parser, so a stale
#    emit would make the whole measurement be about the wrong bytes. This is
#    `js-libs-embed-check`'s build order and the reason it exists.
#  - it selects the row through its own vitest configuration. The file is
#    excluded from the package's default `vitest run`, because it needs a
#    browser and the installed dev certificate, and `just js-libs-embed-check`
#    has to stay runnable without either. Excluded rather than self-skipping: a
#    test that skips when a precondition is missing reports `ok` and exits 0.
#  - it invokes vitest through `yarn … exec` rather than adding a
#    `package.json` script. `nix/webui-csr.nix` fingerprints EVERY workspace
#    member's `package.json` in full — `scripts` included, because the hash is
#    over the file text rather than over its dependency fields — so a script
#    entry here moves `dependencyManifestFingerprint` and every Nix build that
#    reaches the WebUI (`nix build .#ah` among them) then fails at evaluation
#    until `just repin-webui-deps` runs. A test entry point is not worth a
#    dependency repin, so the invocation lives in this recipe instead.
#  - nothing here supplies a certificate. The test reads
#    `/etc/mcl-dev-certs/codetracer.test/{fullchain.pem,key.pem}` and
#    `/etc/mcl-dev-certs/root-ca.crt` from those literal paths, per
#    `metacraft-dev-guidelines/policies/environment-domains-and-dev-certificates.md`
#    §5 — no CA of its own, no path from the environment. A missing leaf FAILS
#    the run and names the path; it never skips. That is M29 unit A2's
#    deliverable, and A2 is infra's work, not this repository's.
#
# No resolution change is needed and none is wanted: the hostname is mapped per
# connection, with Chromium's `--host-resolver-rules` and with SNI on the Node
# client, exactly as the M29 plan's A2 records for this lane.
test-tpwi-m29-c3:
    #!/usr/bin/env bash
    set -euo pipefail
    cd "{{root-dir}}"
    yarn workspace @agent-harbor/embed-protocol run build
    yarn workspace @agent-harbor/embed run build
    yarn workspace @agent-harbor/embed-protocol exec vitest run --config vitest.tpwi-m29-c3.config.ts

# ----------------------------------------------------------------------------
# Edition-split CI: durable-HA *_pg tests against a REAL Postgres
# ----------------------------------------------------------------------------
# Audit-gap G6: no CI job used to provision Postgres, so the large `*_pg` test
# corpus silently SKIPPED in CI and `:status: passing` overstated coverage.
# This recipe is what the OSS CI durable-HA job runs: it stands up a throwaway
# forced-RLS-capable Postgres (scripts/with-ephemeral-postgres.sh), exports a
# superuser DATABASE_URL, and runs the OSS-edition durable-HA `*_pg` suites so
# the Postgres paths ACTUALLY execute (not the SQLite fallback / a silent skip).
# Extra args are forwarded to nextest (e.g. `--no-capture`).
#
# Scope (OSS edition): the durable-HA crate `ah-local-db` (its `*_pg` tests incl.
# the M1/M4-style multi-bind INSERT regression guard + durable_execution_m9/m11)
# and the `ah-cli` durable_execution_* tests, which run the same stores against
# the configured Postgres when DATABASE_URL is a Postgres URL.
#
# Build scope: the packages and test targets are named explicitly. A bare
# `cargo nextest run -E <filter>` builds the workspace's default members
# (`default-members = ["crates/ah-cli"]`) and only then filters, which had two
# consequences, both measured on the Durable-HA Postgres CI job:
#   * no `ah-local-db` test was ever built, so its whole `package(ah-local-db)`
#     arm matched nothing ("48 tests across 9 binaries (260 binaries skipped)",
#     all of them `ah-cli`) and the `*_pg` corpus this gate exists for never ran;
#   * every one of `ah-cli`'s ~270 test binaries was compiled and linked to run
#     9 of them: on a cold ephemeral runner that overran the job's 45-minute
#     timeout, and in other runs an unrelated binary failing to link
#     (`scheduled_task_cli`, `starting_points_capture`: `ld returned 139`)
#     failed the gate.
# The `--test` list is derived from the same file-name prefixes the filterset
# names, so a new `durable_execution_*` file is picked up without editing this
# recipe; the filterset stays the selection of record.
[positional-arguments]
test-durable-ha-pg *args:
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- \
        env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" \
        {{CARGO_DEBUG_ENV}} \
        cargo nextest run -p ah-local-db -p ah-cli \
            $(cd "{{root-dir}}" && for f in \
                crates/ah-local-db/tests/{durable_execution_,test_postgres,scheduled_tasks_integration,executor_features,test_channel_messages,test_tenant}*.rs \
                crates/ah-cli/tests/{durable_execution_,local_refresh_m8,remote_refresh_m9}*.rs; do \
                [ -f "$f" ] && printf -- '--test %s ' "$(basename "$f" .rs)"; done) \
            -E '(package(ah-local-db) & binary(/durable_execution_|test_postgres|scheduled_tasks_integration|executor_features|test_channel_messages|test_tenant/)) | (package(ah-cli) & binary(/durable_execution_|local_refresh_m8|remote_refresh_m9/))' \
            "$@"

# Database migration policy gate (docs/Database-Migrations.md): the genesis
# migration must reproduce the pinned schema of the retired migration chain on
# both backends, every migration file must be pinned and forward-only, and a
# legacy (pre-genesis) database must be recreated automatically while a current
# one is never touched. The PostgreSQL cases panic-not-skip without a real
# server, so this target always provisions one. Runs before the broader hosted
# boot tests so those cannot mask a migration regression.
test-migration-policy-pg:
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- \
        env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" \
        {{CARGO_DEBUG_ENV}} \
        cargo nextest run -p ah-local-db --profile single --no-tests fail \
            --test migration_policy --test legacy_database_recreation

# Product/platform migration-owner split gate. These tests are deliberately
# panic-not-skip when PostgreSQL is absent, so this canonical target always
# provisions a fresh real server before exercising the one-shot migrator and
# the prepared, DDL-free hosted serving path.
#
# THREE of the four legs now cross a workspace boundary, and each `-p` that does
# needs the commercial manifest. `ah-migrate-hosted` moved in phase 2 of the
# parent -> platform dependency inversion and `ah-admin-api` in phase 3; a bare
# `-p <name>` for either resolves to nothing here, so this recipe would exit
# non-zero for a reason unrelated to the gate (or, with a different nextest
# version, pass having run nothing). All four legs still run against the ONE
# ephemeral server this recipe provisions.
test-hosted-serving-split-pg:
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- \
        env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" \
        {{CARGO_DEBUG_ENV}} \
        bash -c 'set -euo pipefail; \
          cargo nextest run -p ah-migrate --profile single; \
          cargo nextest run --manifest-path "{{commercial-manifest}}" \
            --config-file "{{commercial-nextest-config}}" --profile platform-single \
            -p ah-migrate-hosted --test migration_pg; \
          cargo nextest run --manifest-path "{{commercial-manifest}}" \
            --config-file "{{commercial-nextest-config}}" --profile platform-single \
            -p ah-admin-api; \
          cargo nextest run -p ah-rest-server --profile single \
            --test hosted_boot_pg --test hosted_rls_boot'

# Complete ah-migrate package gate: the full-current one-shot against a fresh,
# a current and a legacy (pre-genesis) database, the credential preflight
# matrix, and the restricted-role policy convergence tests. PostgreSQL absence
# is a failure, never a passing skip. (The recipe name predates the removal of
# the legacy signed-context bridge phase; it is kept for CI compatibility.)
#
# TWO invocations because the migrator's tests now live in two workspaces.
# `-p ah-migrate` is the product library's seven unit tests (phase parsing,
# credential preflight, the redacted-key contract, the application-name
# rewrite). The 22 database fixtures moved to `ah-migrate-hosted` in the
# commercial workspace with the hosted-migration implementation they drive, so
# `-p ah-migrate` ALONE would still exit 0 having run nothing that touches
# PostgreSQL — a gate named for the one-shot that no longer exercises it.
# Both run against the one ephemeral server this recipe provisions.
test-ahpr-m01-bridge-phase-pg:
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- \
        env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" \
        {{CARGO_DEBUG_ENV}} \
        bash -c 'set -euo pipefail; \
          cargo nextest run -p ah-migrate --profile single; \
          cargo nextest run --manifest-path "{{commercial-manifest}}" \
            --config-file "{{commercial-nextest-config}}" --profile platform-single \
            -p ah-migrate-hosted --test migration_pg'

# Run the complete source/shallow-Nix contract without building the migrator.
test-ah-migrate-reproducibility-contract:
    @bash "{{root-dir}}/tests/ah-migrate-reproducibility-contract-test"

# Rebuild the exact Linux migrator derivation with Nix's independent
# --rebuild comparison and require stable path/NAR metadata. The script keeps
# complete output in a unique log while the console remains context-efficient.
test-ah-migrate-reproducibility:
    bash "{{root-dir}}/tests/ah-migrate-reproducibility-contract-test"
    bash "{{root-dir}}/scripts/test-ah-migrate-reproducibility.sh"

# Pure module-evaluation guard for the hosted request/worker/maintenance
# credential split. No credential contents or cloud access are required.
test-hosted-credential-split-nix:
    nix eval --impure --raw -f nix-shell-tests/access-point-credential-split.nix
    nix eval --impure --raw -f nix-shell-tests/admin-api-credential-boundary.nix

# Credential-free hosted BYO executor gate: shared enrollment authority,
# tenant-bound gateway placement, durable reconnect/failover, and real-PG
# enrollment stores. This target deliberately strips cloud credentials.
test-hosted-byo-executor-m7:
    ./scripts/test-hosted-byo-executor-m7.sh

# Run manual test of M12 basic execution environment
# See scripts/test-m12-basic-execution.sh for details
test-m12-basic-execution:
    ./scripts/test-m12-basic-execution.sh

# ============================================================================
# Identity Services (M3: Vault PKI, M6: SPIRE)
# ============================================================================
# Provides HashiCorp Vault and SPIFFE/SPIRE for testing identity providers.
# Each git worktree gets its own isolated services and data directories.

# Start Vault and SPIRE identity services for testing
# Use AH_VAULT_TESTS=1 to enable Vault integration tests after starting.
# Note: We save the Nix PATH to a file so child processes can access it.
identity-services-start:
    @echo "Setting up identity services development environment..."
    @source ./scripts/dev-identity-setup.sh && \
        echo "export PATH=\"$PATH\"" > "$AH_IDENTITY_DATA/.nix-path" && \
        process-compose -f process-compose.identity.yaml up -D -U
    @echo ""
    @echo "Identity services started. Use 'just identity-services-logs' to view logs."
    @echo "To run Vault PKI tests: AH_VAULT_TESTS=1 just test-rust-single test_vault_provider_issues_cert"

# Stop Vault and SPIRE identity services
identity-services-stop:
    @source ./scripts/dev-identity-setup.sh && \
        process-compose down -U
    @echo "Identity services stopped."

# View identity services logs
identity-services-logs:
    @source ./scripts/dev-identity-setup.sh && \
        process-compose process logs -U -N default -f

# Show identity services status
identity-services-status:
    @source ./scripts/dev-identity-setup.sh && \
        process-compose list -U

# Print Vault connection information for this worktree
identity-vault-info:
    @source ./scripts/dev-identity-setup.sh && \
        echo "Vault Address: $AH_VAULT_ADDR" && \
        echo "Root Token: $AH_VAULT_DEV_ROOT_TOKEN" && \
        echo "PKI Role: pki_int/issue/executor" && \
        echo "" && \
        echo "Test with:" && \
        echo "  export VAULT_ADDR=$AH_VAULT_ADDR" && \
        echo "  export VAULT_TOKEN=$AH_VAULT_DEV_ROOT_TOKEN" && \
        echo "  vault write pki_int/issue/executor common_name=test.agent-harbor.local"

# Print SPIRE Workload API socket path for this worktree
identity-spire-info:
    @source ./scripts/dev-identity-setup.sh && \
        echo "SPIRE Agent Socket: $AH_SPIRE_SOCKET" && \
        echo "SPIFFE Endpoint: $SPIFFE_ENDPOINT_SOCKET" && \
        echo "Trust Domain: $AH_SPIRE_TRUST_DOMAIN" && \
        echo "" && \
        echo "Test with:" && \
        echo "  spire-agent api fetch x509 -socketPath $AH_SPIRE_SOCKET"

# Run Vault PKI integration tests with dev services
test-vault-pki: identity-services-start
    @echo "Running Vault PKI integration tests..."
    @source ./scripts/dev-identity-setup.sh && \
        AH_VAULT_TESTS=1 "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p ah-identity-provider --test '*vault*' --no-fail-fast
    @echo "Vault PKI tests completed."

# ============================================================================
# TypeScript Loop Driver Targets (M13+)
# ============================================================================

# Build the TypeScript loop driver package
# This is the M13 verification target - verifies the project compiles without errors
# Don't go through `yarn workspace … run build`. Under Windows
# cmd.exe (the shell yarn uses to execute the `tsc` script) PATH
# does not consistently include the hoisted root
# `node_modules/.bin` when invoked deep in a recipe chain, so
# tsc.cmd is intermittently not found and the recipe fails with
# `'tsc' is not recognized as an internal or external command`.
# Invoke the TypeScript compiler directly via Node against the
# workspace's `tsconfig.json` (cwd = the workspace dir) — no
# PATH dependency, no yarn shell wrapper.
#
# Build order matters: each package resolves its imports through the
# `types`/`main` entries of the ones before it, which point into their `dist/`.
# Building `ah-lib` before `sdk`/`milestones-file` fails on a clean checkout
# with "Cannot find module '@agent-harbor/sdk'".
#
# `embed-protocol` is here because `@agent-harbor/embed` started importing it in
# M27 (`js-libs-embed-check` records that build order) and nothing added it to
# this list, which is the ONE place ci.yml's TypeScript matrix builds sibling
# dists -- its "Build TypeScript packages" step runs exactly this recipe. So
# every `TypeScript tests | embed` run since has failed to COLLECT, all four
# suites, on
#
#   Error: Failed to resolve entry for package "@agent-harbor/embed-protocol".
#
# which is a missing `dist/`, not a test. It belongs here and not in
# `test-embed` for the reason the `test-typescript` comment gives: rewriting a
# `dist/` underneath a running vitest produces phantom failures, so the build
# runs once, before any suite starts.
# Stage the Node.js packages ah-lib/dist loads (the SDK packages and their
# dependencies) into target/ah-lib-runtime/node_modules, which every Electron
# bundle ships as ah-lib/node_modules (electron-builder.yml). Without it an
# installed app's `ah exec <workflow>` fails with "Cannot find module
# '@agent-harbor/workflow-sdk'" (scripts/stage-ah-lib-runtime.py).
stage-ah-lib-runtime: build-loop-driver
    python3 "{{root-dir}}/scripts/stage-ah-lib-runtime.py" --dest "{{root-dir}}/target/ah-lib-runtime"

# Validate ah-lib's runtime staging: the closure, its refusals, a real
# workflow loading its SDK from a packaged layout, and the Electron wiring.
test-stage-ah-lib-runtime: build-loop-driver
    @python3 "{{root-dir}}/tests/stage_ah_lib_runtime_test.py"

# Compiles the TypeScript that `ah review`, `ah exec` and the ah-lib tests run.
# ah-lib/ is compiled in build mode (`tsc -b`, with its build state in
# node_modules/.cache/ah-lib/, outside the embedded tree; ah-lib/tsconfig.json):
# crates/ah-lib-loader embeds all of ah-lib/ and reruns on its mtimes, so a
# plain `tsc`, which rewrites every file of ah-lib/dist/ on each run, made
# ah-lib-loader and every crate above it stale on every test run. Build mode
# rewrites nothing when no source changed and re-emits deleted outputs (plain
# `--incremental` does not). The test recipes list this recipe BEFORE
# `build-rust-test-binaries`, so that pre-build already sees the final ah-lib/
# and the nextest setup scripts that rebuild with its selection find it current
# (issues/2026-11-24-the-llm-api-proxy-setup-script-recompiles-ah-lib-loader-and-its-dependents-on-every-package-run.org).
# Checked by `just test-build-loop-driver-keeps-ah-lib`.
build-loop-driver:
    if [ ! -e node_modules/@agent-harbor/milestones-file ] || [ ! -e node_modules/@agent-harbor/rest-client ] || [ ! -e node_modules/@agent-harbor/sse-client ] || [ ! -e node_modules/@agent-harbor/sdk ] || [ ! -e node_modules/@agent-harbor/workflow-sdk ] || [ ! -e node_modules/@agent-harbor/embed-protocol ]; then yarn install --immutable; fi
    cd js-libs/rest-client && node ../../node_modules/typescript/bin/tsc
    cd js-libs/sse-client && node ../../node_modules/typescript/bin/tsc
    cd js-libs/milestones-file && node ../../node_modules/typescript/bin/tsc
    cd js-libs/sdk && node ../../node_modules/typescript/bin/tsc
    cd js-libs/embed-protocol && node ../../node_modules/typescript/bin/tsc
    cd packages/workflow-sdk && node ../../node_modules/typescript/bin/tsc
    cd ah-lib && node ../node_modules/typescript/bin/tsc -b
    cd packages/loop-driver && node ../../node_modules/typescript/bin/tsc

# `build-loop-driver` leaves ah-lib/ untouched when nothing changed and restores
# deleted outputs (scripts/tests/test-build-loop-driver-keeps-ah-lib.sh).
test-build-loop-driver-keeps-ah-lib:
    bash scripts/tests/test-build-loop-driver-keeps-ah-lib.sh

# Run loop driver tests.
#
# `test:run`, not `test`. The package's `test` script is bare `vitest`, which
# is WATCH mode everywhere `CI` is unset — so this recipe used to exit only in
# CI and hang on a developer's terminal. A recipe an aggregate or a CI job
# calls must terminate on its own, not because of an environment variable.
test-loop-driver:
    yarn workspace @agent-harbor/loop-driver run test:run

# Run the workflow SDK tests (arg parsing, prompt templates, refinement ledger,
# graph constructors).
#
# Two runners, for the reason `test-sdk` has two: vitest checks runtime
# behaviour, and `tsc -p tsconfig.eslint.json` type-checks the tests, which is
# where the graph builder's compile-time claims live (`tests/graph.test.ts`
# asserts with `@ts-expect-error` that a path its output schema does not declare,
# or a closure in an expression slot, fails to compile). The package imports
# `@agent-harbor/sdk` through its `dist/`, so run `just build-loop-driver` first
# on a clean checkout (`test-typescript` and CI do).
test-workflow-sdk:
    yarn workspace @agent-harbor/workflow-sdk run test:run
    cd packages/workflow-sdk && node ../../node_modules/typescript/bin/tsc --noEmit -p tsconfig.eslint.json

# Run the TaskOrchestrationSDK client tests.
#
# TWO runners, because two different claims are under test. `vitest` checks
# runtime behaviour; `tsc -p tsconfig.tests.json` checks the TYPES, and that
# second half is not optional — `tests/schema-types.type-test.ts` asserts, via
# `@ts-expect-error`, that reading a field a schema does not declare fails to
# compile. A regression that widened a schema'd result back to `unknown` would
# leave every runtime test green.
#
# The Python client (`python-libs/agent-harbor-sdk`) mirrors the same REST
# surface, so it runs here too (`test-sdk-python`): a defect in one client's
# contract handling is usually a defect in both, and a separate target that
# nothing aggregated would never run in CI's `sdk` leg.
test-sdk:
    cd js-libs/sdk && node ../../node_modules/vitest/vitest.mjs run
    cd js-libs/sdk && node ../../node_modules/typescript/bin/tsc -p tsconfig.tests.json
    just test-sdk-python

# Run the Python TaskOrchestrationSDK client tests.
#
# stdlib `unittest`, not pytest: the package has no dependencies and the dev
# shell's python3 carries no pytest. `-m unittest` puts the package directory
# on `sys.path`, which is how the tests import `agent_harbor` uninstalled.
# Each test writes its own log under the system temp dir and prints the path
# only when it fails.
test-sdk-python:
    cd python-libs/agent-harbor-sdk && python3 -m unittest discover -s tests -p 'test_*.py'

# Run the @agent-harbor/embed-protocol suite (TPWI M11).
#
# This package is the SDK<->embed `postMessage` protocol: the inverted
# handshake, peer pinning, the type allowlist, and the framed re-auth red-team
# suite. Its three tests are M11's named verification entries
# (`t_postmessage_binding_matrix`, `t_embed_never_reads_parent_origin`,
# `t_framed_reauth_redteam_suite`).
#
# Two runners, for the same reason `test-sdk` has two: vitest for the runtime
# behaviour, and `tsc -p tsconfig.tests.json` because the tests are outside the
# build tsconfig's `rootDir` and would otherwise be type-checked by nothing.
test-embed-protocol:
    cd js-libs/embed-protocol && node ../../node_modules/vitest/vitest.mjs run
    cd js-libs/embed-protocol && node ../../node_modules/typescript/bin/tsc -p tsconfig.tests.json

# Run the @agent-harbor/embed suite (TPWI M13).
#
# This package is the SITE-facing embed SDK: the typed state machine and its
# nine-code error taxonomy, grant restore by client class, and the site-side
# enforcement layer that freezes the tool manifest. Its named verification entry
# is `t_sdk_state_machine_contract`.
#
# Two runners, for the same reason `test-embed-protocol` has two: vitest for the
# runtime behaviour, and `tsc -p tsconfig.tests.json` because the tests are
# outside the build tsconfig's `rootDir` and would otherwise be type-checked by
# nothing — and because the state machine's contract is partly a TYPE claim
# (`outcomeFor` is an exhaustive switch, so an error code added without an
# outcome is a compile error rather than a runtime one).
test-embed:
    cd js-libs/embed && node ../../node_modules/vitest/vitest.mjs run
    cd js-libs/embed && node ../../node_modules/typescript/bin/tsc -p tsconfig.tests.json

# Run the SDK release job (TPWI M13 residual 1).
#
# Three steps, and only the middle one is Rust: the SDK package's own `build`
# script writes `js-libs/embed/dist`, `ah-sdk-release` measures THAT output
# through `BundleBuilder::conforming` and writes the record the deployment plan
# reads plus the tree head an auditor fetches, and CI publishes them.
#
# The third step is the one that differs between here and CI, and it is the only
# one: `log.agent-harbor.com` is served out of a private R2 bucket, so uploading
# to it needs credentials this recipe deliberately does not want. CI brackets
# this recipe with `scripts/publish-sdk-transparency-log.sh fetch` and
# `... publish`; locally the same measurer runs over the same log file, which
# accumulates under `{{out}}` instead of in the bucket. What is NOT different is
# the gate: the script publishes nothing unless
# `ah-sdk-release --check-publishable` admits the head, and that is the same
# decision in both places because it is one function.
#
# Everything the record identifies the build by is DERIVED here rather than
# passed in: the release id from the package's own `version`, the commit and
# `SOURCE_DATE_EPOCH` from git. A transcribed commit id would be exactly the
# "published constant that is not a check" this campaign keeps finding.
#
# `channel` defaults to `preview`. `production` is expected to FAIL today and
# that is the point: a production record must carry an ES256 signature over the
# manifest and over the tree head, no P-256 release key is provisioned in this
# repository family, and the job refuses rather than publishing an unsigned
# record. See the module header of
# `platform/crates/ah-platform-api/src/bin/ah-sdk-release.rs`.
#
# The measurer lives in the PRIVATE platform workspace, because that is where
# the bundler and the transparency log's release layer live, and the dependency
# direction is platform -> parent and never the reverse. A checkout without the
# submodule cannot run this recipe, and it says so rather than measuring
# nothing.
sdk-release out="target/sdk-release" channel="preview" release-id="" log="":
    #!/usr/bin/env bash
    set -euo pipefail
    cd "{{root-dir}}"
    if [ ! -d platform/crates/ah-platform-api ]; then
      echo "ERROR: the private platform checkout is absent, so the SDK measurer cannot be built." >&2
      exit 1
    fi
    release_id="{{release-id}}"
    if [ -z "$release_id" ]; then
      version="$(node -e 'process.stdout.write(require("./js-libs/embed/package.json").version)')"
      release_id="ah-embed@${version}"
    fi
    commit="$(git rev-parse HEAD)"
    epoch="$(git log -1 --format=%ct HEAD)"
    # The log's accumulated entries. ALWAYS passed, so the measurer appends this
    # run's leaf to it and the NEXT run has a previous head to prove consistency
    # against. An absent file is an empty log and the first release -- which
    # `load_log` distinguishes from a present-but-unreadable one, because
    # silently starting a new log is the one thing the append-only property
    # exists to prevent. In CI the file is downloaded from the served bucket
    # first (`scripts/publish-sdk-transparency-log.sh fetch`); locally it is
    # whatever previous local runs left, which is the right local analogue.
    log_file="{{log}}"
    if [ -z "$log_file" ]; then
      log_file="{{out}}/sdk-log.txt"
    fi
    echo "building @agent-harbor/embed ${release_id} from ${commit} (SOURCE_DATE_EPOCH=${epoch})"
    rm -rf js-libs/embed/dist
    # The dependency first. `@agent-harbor/embed` depends on
    # `@agent-harbor/embed-protocol`, whose `package.json` resolves to `dist/`,
    # so `tsc` cannot even resolve the import until the protocol package has
    # been emitted (TS2307, not a type error). That is the order
    # `js-libs-embed-check` documents; this recipe was written the day after the
    # dependency landed and never followed it, so no SDK release has ever built.
    (cd js-libs/embed-protocol && node ../../node_modules/typescript/bin/tsc)
    (cd js-libs/embed && node ../../node_modules/typescript/bin/tsc)
    cargo run --locked --manifest-path platform/Cargo.toml -p ah-platform-api --bin ah-sdk-release -- \
      --dist "{{root-dir}}/js-libs/embed/dist" \
      --build-root "{{root-dir}}" \
      --release-id "$release_id" \
      --source-commit "$commit" \
      --source-date-epoch "$epoch" \
      --out "{{out}}" \
      --log "$log_file" \
      --channel "{{channel}}"

# Run the loop-mode E2E matrix: every loop mode through the real `ah` binary AND
# the real agent CLI, with only the LLM provider mocked by `llm-api-proxy
# test-server`. The agents do not share an argv contract — nor even an API
# dialect — so a claude-only suite would not notice a loop that had become
# claude-shaped.
#
# Both binaries are prerequisites, not conveniences: the harness SKIPS every
# case when either is missing (`Unavailable::AhBinary` / `ProxyBinary`), so a
# recipe that forgot one would report a green run that tested nothing.
test-loop-modes:
    cargo build --bin ah
    cargo build -p llm-api-proxy --bin llm-api-proxy
    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c 'cargo nextest run -p loop-modes-e2e'

# Run the ah-lib loop tests (the generation pipelines, against a scripted provider).
# ah-lib deliberately has no package.json — the whole tree is embedded into the
# `ah` binary, so a node_modules/ here would be embedded with it. Vitest and its
# dependencies resolve from the repo root instead.
test-ah-lib:
    cd ah-lib && node ../node_modules/vitest/vitest.mjs run

# Run the VS Code extension's unit tests (vitest, no editor).
#
# Includes the editor surface of the derived-mockup disclaimer (Design-First
# M4): `src/webview/feedback-banner.test.ts` renders the sidebar's feedback
# banner -- the component the webview mounts -- from the shared ReplyInputVM.
# The extension consumes `@agent-harbor/webui-shared` (and through it
# `@agent-harbor/rest-client`) as built packages, exactly as its bundle does,
# so their `dist/` is built first; the editor-launching WebdriverIO suites are
# separate (`yarn workspace agent-harbor-vscode-extension run test:wdio`).
test-vscode-extension: webui-build-libs
    cd ide-plugins/vscode && node ../../node_modules/vitest/vitest.mjs run

# Run the .milestones.org parser/writer tests.
#
# `tests/campaign-plans.test.ts` runs against every plan in `specs/`
# rather than a fixture, which is the whole point: `ah implement` shipped unable
# to read any plan past ~95 KB because every test of this parser used a fixture
# a few kilobytes long. It is slow (about a minute) for the same reason — the
# largest input is 450 KB and one case is ten times that.
#
# The CROSS-parser half lives on the Rust side, in
# `cargo nextest run -p ah-cli --test milestone_parser_conformance`, because it
# has to run both implementations; this recipe covers the TypeScript one alone.
test-milestones-file:
    cd js-libs/milestones-file && node ../../node_modules/vitest/vitest.mjs run

# Every TypeScript suite in the workspace, in one command.
#
# This is the TypeScript half of `just test-all`, factored out so it can be run
# on its own. Two reasons it is a separate recipe rather than five more lines
# inside `test-all`:
#
#  - `test-all` opens with a five-second "this can lock up your machine"
#    warning that exists for the Rust/AgentHarborFS/electron load. These suites are
#    minutes of Node at most, and nothing here mounts a filesystem or spawns a
#    linker, so `just test-typescript` gives you the cheap half with no warning
#    and no sleep. The guard on the Rust path is untouched.
#  - CI runs the five suites as separate parallel jobs (the `typescript`
#    matrix in .github/workflows/ci.yml, gated by `typescript-tests`), so the
#    aggregate must not be the only way to invoke them.
#
# `build-loop-driver` is a dependency, not a suggestion: `ah-lib/tests` import
# `@agent-harbor/{sdk,workflow-sdk,milestones-file}` and `packages/loop-driver`
# imports `@agent-harbor/milestones-file`, all of which resolve through each
# package's `dist/`. On a clean checkout there is no `dist/` and every one of
# those files fails to collect. It runs ONCE, here, before any suite starts —
# rewriting `dist/` underneath a running vitest produces phantom failures, so
# never put the build inside the individual suite recipes.
#
# The WebUI and Electron TypeScript suites are NOT here; they need browsers and
# a display server and have their own targets (`just webui-test-all`,
# `just electron-test-all`) and their own workflows. The VS Code extension's
# unit suite is here (it needs neither); its editor-driving WebdriverIO suites
# are not.
#
# Ordered cheapest-first, so the aggregate reports a broken suite in seconds
# where it can. Measured wall-clock on one developer machine: workflow-sdk <1s,
# sdk ~13s, loop-driver ~1min, ah-lib ~8min, milestones-file ~20min. The VS
# Code extension runs last although it is quick, because its recipe builds the
# WebUI libraries (rest-client among them) and no suite may be running while a
# `dist/` it reads is rewritten.
test-typescript: build-loop-driver
    just test-workflow-sdk
    just test-embed-protocol
    just test-embed
    just test-sdk
    just test-loop-driver
    just test-ah-lib
    just test-milestones-file
    just test-vscode-extension

# Run loop driver CLI
# Usage: just run-loop-driver --help
#        just run-loop-driver parse specs/Long-Horizon-Loop-Driver.milestones.org
run-loop-driver *args:
    cd packages/loop-driver && node dist/cli.js {{args}}

# ============================================================================
# Linux Package Bundling
# ============================================================================
# Generate distributable Linux packages in two variants:
#
# 1. Lightweight packages (default): `bundle-deb`, `bundle-rpm`
#    - Built with nfpm from portable binaries (no fixed size: see
#      specs/Packaging.md, Distribution Formats)
#    - Use system dynamic linker (no Nix dependency)
#    - Declare proper system package dependencies (fuse3)
#    - Recommended for standard distribution
#
# 2. Nix bundler packages: `bundle-deb-fs-nix`, `bundle-rpm-fs-nix` (agent-harbor-fs only)
#    - Built with NixOS/bundlers (~23 MB)
#    - Fully self-contained with Nix store closure
#    - No external dependencies required
#    - Use for offline/air-gapped environments
#
# M13/M18: Linux Package Split and Naming
# ----------------------------------------
# Packages are split into modular components:
#   - agent-harbor-fs:       AgentHarborFS filesystem components
#   - agent-harbor-ai-tools: codex, codex-acp, claude-code-acp
#   - agent-harbor:          the CLI and the Electron app; depends on both
#   (the CLI-only agent-harbor-cli is retired: BPP-M2p)
#
# Package naming after M18:
#   - agent-harbor_*.deb     (lightweight, default)
#   - agent-harbor-fs-nix_*.deb (Nix bundler, self-contained)

# Package portable + musl-static Linux CLI tarballs (release pipeline).
package-portable-linux-tarballs version arch="x86_64":
    ./scripts/package-portable-linux-tarballs.sh {{version}} {{arch}}

# Verify the portable + static Linux tarballs have no /nix/store deps (M25),
# and that the portable one carries what its repackagers rely on (oq,
# ah-mcp-connector and llm-api-proxy beside ah, the approval polkit action;
# IS-M2).
verify-portable-linux-tarballs version arch="x86_64":
    ./scripts/verify-package-deps.sh agent-harbor-portable-{{version}}-{{arch}}-linux.tar.gz
    ./scripts/verify-portable-linux-tarball-contents.sh agent-harbor-portable-{{version}}-{{arch}}-linux.tar.gz
    ./scripts/verify-package-deps.sh --check-static agent-harbor-static-{{version}}-{{arch}}-linux.tar.gz

# The contents check alone, for the aarch64 release job, which builds no static
# tarball for verify-portable-linux-tarballs to check (IS-M2).
verify-portable-linux-tarball-contents version arch="x86_64":
    ./scripts/verify-portable-linux-tarball-contents.sh agent-harbor-portable-{{version}}-{{arch}}-linux.tar.gz

# Collect the Nix-bundler Linux packages into dist/ (release pipeline).
collect-linux-artifacts:
    ./scripts/collect-linux-artifacts.sh

# M25: verify the lightweight dist/ packages have no /nix/store deps (release pipeline).
verify-lightweight-packages-m25:
    ./scripts/verify-lightweight-packages-m25.sh

# Collect electron-builder Linux packages for an arch (x64/arm64) into dist/.
collect-electron-artifacts arch:
    ./scripts/collect-electron-artifacts.sh {{arch}}

# Build the unsigned macOS Electron .app (arm64) + prerequisites (release pipeline).
# Depends on `stage-ah-lib-runtime` as every `build-electron-*` recipe does:
# beforePack.cjs refuses to package without ah-lib's compiled workflows and
# staged runtime packages, which is how release dry run 44756029326's macOS
# job failed (tests/electron_build_outputs_test.py,
# `release_recipes_stage_the_ah_lib_runtime`).
build-macos-electron-app version: stage-ah-lib-runtime
    ./scripts/build-macos-electron-app.sh {{version}}

# Package the standalone macOS arm64 CLI tarball (release pipeline).
# Depends on the portable onnxruntime closure so `ah`'s @rpath/libonnxruntime
# dependency is bundled next to the binary (self-contained on non-Nix machines).
package-macos-cli-tarball: build-onnxruntime-portable-darwin
    ./scripts/package-macos-cli-tarball.sh --triple aarch64-apple-darwin --arch arm64

# Verify the macOS arm64 CLI tarball is portable (release pipeline).
verify-macos-cli-tarball:
    ./scripts/verify-macos-cli-tarball-deps.sh ah-macos-arm64.tar.gz

# Build lightweight agent-harbor .deb package (default, recommended)
bundle-deb:
    ./scripts/build-lightweight-packages.sh deb agent-harbor

# Build lightweight agent-harbor-fs .deb package
bundle-deb-fs:
    ./scripts/build-lightweight-packages.sh deb agent-harbor-fs

# Build all lightweight .deb packages
bundle-deb-all:
    ./scripts/build-lightweight-packages.sh deb all

# Build lightweight agent-harbor .rpm package (default, recommended)
bundle-rpm:
    ./scripts/build-lightweight-packages.sh rpm agent-harbor

# Build lightweight agent-harbor-fs .rpm package
bundle-rpm-fs:
    ./scripts/build-lightweight-packages.sh rpm agent-harbor-fs

# Build agent-harbor-archive-keyring, the .deb and .rpm of the keys in
# packaging/keys/ that sign the APT and YUM repositories (specs/Packaging.md
# § "The release key and its keyring package"). No Nix build.
bundle-archive-keyring-deb:
    ./scripts/build-lightweight-packages.sh deb agent-harbor-archive-keyring

bundle-archive-keyring-rpm:
    ./scripts/build-lightweight-packages.sh rpm agent-harbor-archive-keyring

# Build all lightweight .rpm packages
bundle-rpm-all:
    ./scripts/build-lightweight-packages.sh rpm all

# Build lightweight agent-harbor Arch Linux package (default, recommended)
bundle-archlinux:
    ./scripts/build-lightweight-packages.sh archlinux agent-harbor

# Build lightweight agent-harbor-fs Arch Linux package
bundle-archlinux-fs:
    ./scripts/build-lightweight-packages.sh archlinux agent-harbor-fs

# Build all lightweight Arch Linux packages
bundle-archlinux-all:
    ./scripts/build-lightweight-packages.sh archlinux all

# Build lightweight agent-harbor Alpine package (default, recommended)
bundle-apk:
    ./scripts/build-lightweight-packages.sh apk agent-harbor

# Build lightweight agent-harbor-fs Alpine package
bundle-apk-fs:
    ./scripts/build-lightweight-packages.sh apk agent-harbor-fs

# Build all lightweight Alpine packages
bundle-apk-all:
    ./scripts/build-lightweight-packages.sh apk all

# ============================================================================
# M20: AI Tools Package Targets
# ============================================================================
# Build agent-harbor-ai-tools package (codex, codex-acp, claude-code-acp)
# These binaries can be installed independently or as part of agent-harbor.

# Build lightweight agent-harbor-ai-tools .deb package
bundle-ai-tools-deb:
    ./scripts/build-lightweight-packages.sh deb agent-harbor-ai-tools

# Build lightweight agent-harbor-ai-tools .rpm package
bundle-ai-tools-rpm:
    ./scripts/build-lightweight-packages.sh rpm agent-harbor-ai-tools

# Build lightweight agent-harbor-ai-tools Arch Linux package
bundle-ai-tools-arch:
    ./scripts/build-lightweight-packages.sh archlinux agent-harbor-ai-tools

# Build lightweight agent-harbor-ai-tools Alpine package
bundle-ai-tools-apk:
    ./scripts/build-lightweight-packages.sh apk agent-harbor-ai-tools

# Build all lightweight agent-harbor-ai-tools packages
bundle-ai-tools-all:
    ./scripts/build-lightweight-packages.sh deb agent-harbor-ai-tools
    ./scripts/build-lightweight-packages.sh rpm agent-harbor-ai-tools
    ./scripts/build-lightweight-packages.sh archlinux agent-harbor-ai-tools
    ./scripts/build-lightweight-packages.sh apk agent-harbor-ai-tools

# ============================================================================
# Nix Bundler Packages (agent-harbor-fs only, self-contained, ~23 MB)
# ============================================================================
# These targets produce fully self-contained packages using NixOS/bundlers.
# The packages include the entire Nix store closure, making them larger but
# completely dependency-free. Use these for:
#   - Air-gapped environments
#   - Systems without fuse3 available
#   - Complete isolation from system libraries
#
# Bundler functions are re-exported in nix/packages.nix.

# Bundle the agent-harbor-fs package as a .deb file (Nix bundler). The release
# bundles no other package with the Nix bundler: the agent-harbor .deb/.rpm and
# AppImage recipes were removed in BPP-M2n (specs/Packaging.md, "1. Nix Bundler
# Packages").
bundle-deb-fs-nix:
    ./scripts/bundle-linux-package.sh deb agent-harbor-fs

# Bundle the agent-harbor-fs package as an .rpm file (Nix bundler)
bundle-rpm-fs-nix:
    ./scripts/bundle-linux-package.sh rpm agent-harbor-fs

# Verify a .deb package installs correctly in a Debian-based container
# Usage: just verify-deb <path-to-deb> [distro]
# Supported distros: ubuntu:24.04 (default), ubuntu:22.04, debian:12, debian:11
verify-deb path distro="ubuntu:24.04":
    ./scripts/verify-deb-install.sh --distro "{{distro}}" "{{path}}"

# Verify an .rpm package installs correctly in an RPM-based container
# Usage: just verify-rpm <path-to-rpm> [distro]
# Supported distros: fedora:40 (default), fedora:41, rockylinux:9, almalinux:9
verify-rpm path distro="fedora:40":
    ./scripts/verify-rpm-install.sh --distro "{{distro}}" "{{path}}"

# Verify .deb package across all supported distros
# Usage: just verify-deb-all-distros <path-to-deb>
verify-deb-all-distros path:
    ./scripts/verify-deb-all-distros.sh "{{path}}"

# Verify .rpm package across all supported distros
# Usage: just verify-rpm-all-distros <path-to-rpm>
verify-rpm-all-distros path:
    ./scripts/verify-rpm-all-distros.sh "{{path}}"

# Verify an Arch Linux package installs correctly in an Arch container
# Usage: just verify-arch <path-to-pkg.tar.zst>
verify-arch path:
    ./scripts/verify-arch-install.sh "{{path}}"

# Verify an Alpine package installs correctly in an Alpine container
# Usage: just verify-alpine <path-to-apk>
verify-alpine path:
    ./scripts/verify-alpine-install.sh "{{path}}"

# ============================================================================
# APT/YUM Package Repositories
# ============================================================================
#
# These targets generate static APT, YUM, Alpine APK, and Arch Linux repositories
# from the .deb, .rpm, .apk, and .pkg.tar.zst packages produced by the bundle-*
# targets. The repositories can be hosted on any static file server
# (Cloudflare R2, S3, nginx, etc.).
#
# Workflow:
#   1. Build packages: just bundle-deb && just bundle-rpm && just bundle-apk && just bundle-archlinux
#   2. Build repos:    just build-apt-repo && just build-yum-repo && just build-alpine-repo && just build-arch-repo
#   3. Test locally:   just verify-apt-repo && just verify-yum-repo && just verify-alpine-repo && just verify-arch-repo
#   4. Upload:         just upload-repos
#
# Environment variables for production:
#   GPG_KEY_ID                 - GPG key fingerprint for signing (APT, YUM, Arch)
#   APK_RSA_KEY                - RSA private key path for Alpine signing
#   CLOUDFLARE_ACCOUNT_ID      - Cloudflare account ID for R2
#   R2_ACCESS_KEY_ID   - R2 access key ID
#   R2_SECRET_ACCESS_KEY   - R2 secret access key

# Build APT repository from .deb packages (requires reprepro)
# Usage: just build-apt-repo [input-dir] [output-dir]
# Default input: dist/packages, Default output: dist/apt-repo
# Use --skip-signing for local testing without GPG
build-apt-repo input="dist/packages" output="dist/apt-repo" *args="":
    ./scripts/build-apt-repo.sh -i "{{input}}" -o "{{output}}" {{args}}

# Build APT repository without GPG signing (for local testing)
build-apt-repo-unsigned input="dist/packages" output="dist/apt-repo":
    ./scripts/build-apt-repo.sh -i "{{input}}" -o "{{output}}" --skip-signing

# Build YUM repository from .rpm packages (requires createrepo_c)
# Usage: just build-yum-repo [input-dir] [output-dir]
# Default input: dist/packages, Default output: dist/yum-repo
# Use --skip-signing for local testing without GPG
build-yum-repo input="dist/packages" output="dist/yum-repo" *args="":
    ./scripts/build-yum-repo.sh -i "{{input}}" -o "{{output}}" {{args}}

# Build YUM repository without GPG signing (for local testing)
build-yum-repo-unsigned input="dist/packages" output="dist/yum-repo":
    ./scripts/build-yum-repo.sh -i "{{input}}" -o "{{output}}" --skip-signing

# Build Alpine APK repository from .apk packages
# Usage: just build-alpine-repo [input-dir] [output-dir]
# Default input: dist/packages, Default output: dist/apk-repo
# Use --unsigned for local testing without RSA signing
build-alpine-repo input="dist/packages" output="dist/apk-repo" *args="":
    ./scripts/build-alpine-repo.sh -i "{{input}}" -o "{{output}}" {{args}}

# Build Alpine APK repository without RSA signing (for local testing)
build-alpine-repo-unsigned input="dist/packages" output="dist/apk-repo":
    ./scripts/build-alpine-repo.sh -i "{{input}}" -o "{{output}}" --unsigned

# Build Arch Linux repository from .pkg.tar.zst packages (requires repo-add)
# Usage: just build-arch-repo [input-dir] [output-dir]
# Default input: dist/packages, Default output: dist/arch-repo
# Use --unsigned for local testing without GPG signing
build-arch-repo input="dist/packages" output="dist/arch-repo" *args="":
    ./scripts/build-arch-repo.sh -i "{{input}}" -o "{{output}}" {{args}}

# Build Arch Linux repository without GPG signing (for local testing)
build-arch-repo-unsigned input="dist/packages" output="dist/arch-repo":
    ./scripts/build-arch-repo.sh -i "{{input}}" -o "{{output}}" --unsigned

# Verify APT repository works correctly in an Ubuntu container
# Usage: just verify-apt-repo [repo-path-or-url]
verify-apt-repo repo="dist/apt-repo":
    ./scripts/verify-apt-repo.sh "{{repo}}"

# Verify YUM repository works correctly in a Fedora container
# Usage: just verify-yum-repo [repo-path-or-url]
verify-yum-repo repo="dist/yum-repo":
    ./scripts/verify-yum-repo.sh "{{repo}}"

# Verify Alpine APK repository works correctly in an Alpine container
# Usage: just verify-alpine-repo [repo-path-or-url]
verify-alpine-repo repo="dist/apk-repo":
    ./scripts/verify-alpine-repo.sh "{{repo}}"

# Verify Arch Linux repository works correctly in an Arch container
# Usage: just verify-arch-repo [repo-path-or-url]
verify-arch-repo repo="dist/arch-repo":
    ./scripts/verify-arch-repo.sh "{{repo}}"

# Upload repositories to Cloudflare R2
# Requires: CLOUDFLARE_ACCOUNT_ID, R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY
upload-repos *args="":
    ./scripts/upload-repo-cloudflare.sh {{args}}

# Stage versioned macOS CLI tarballs in the public Homebrew tap repository.
# Requires: HOMEBREW_TAP_SSH_KEY for SSH remotes.
stage-homebrew-tap-release-assets version tarball_dir="dist" *args="":
    ./scripts/stage-homebrew-tap-release-assets.sh --version "{{version}}" --tarball-dir "{{tarball_dir}}" {{args}}

# Dry run of Homebrew tap release asset staging.
stage-homebrew-tap-release-assets-dry-run version tarball_dir="dist":
    ./scripts/stage-homebrew-tap-release-assets.sh --version "{{version}}" --tarball-dir "{{tarball_dir}}" --dry-run

# Upload APT repository only
upload-apt-repo:
    ./scripts/upload-repo-cloudflare.sh --apt-only

# Upload YUM repository only
upload-yum-repo:
    ./scripts/upload-repo-cloudflare.sh --yum-only

# Upload Alpine APK repository only
upload-alpine-repo:
    ./scripts/upload-repo-cloudflare.sh --apk-only

# Upload Arch Linux repository only
upload-arch-repo:
    ./scripts/upload-repo-cloudflare.sh --arch-only

# Dry run of repository upload (show what would be uploaded)
upload-repos-dry-run:
    ./scripts/upload-repo-cloudflare.sh --dry-run

# ============================================================================
# Install Script (curl | sh installer)
# ============================================================================
# The install script (install/, bundled by scripts/bundle-install-script.sh)
# provides a one-liner installation experience:
#   curl -fsSL https://install.agent-harbor.com | sh
#
# It detects the OS/distro and configures the appropriate package repository.

# Install-script tests: see test-install-script-posix-entry, -one-dispatcher,
# -native-routes, -nix-route, -distro-harness and -ci-contract (no packages
# needed), test-install-script-distro (containers, production repositories),
# and the end-to-end recipes below.

# ============================================================================
# Install Script E2E Testing (M19)
# ============================================================================
# End-to-end testing of install.sh using temporary test repositories.
# This builds unsigned package repositories, serves them via HTTP, and
# verifies install.sh works correctly in Docker containers.
#
# Workflow:
#   1. Build packages: just bundle-deb && just bundle-rpm && just bundle-apk && just bundle-archlinux
#   2. Build test repos: just build-test-repos
#   3. Serve repos: just serve-test-repos
#   4. Test install.sh: just verify-install-script-e2e ubuntu:24.04
#
# Or use the all-in-one target (requires packages in dist/):
#   just test-install-script-e2e

# Build test repositories from packages in dist/
# Creates unsigned repos suitable for testing install.sh
# Usage: just build-test-repos [input-dir] [output-dir]
build-test-repos input="dist" output="dist/test-repos":
    ./scripts/build-test-repos.sh -i "{{input}}" -o "{{output}}"

# Serve test repositories via HTTP
# Starts a Python HTTP server serving the test repos directory
# Usage: just serve-test-repos [directory] [port]
serve-test-repos dir="dist/test-repos" port="8080":
    ./scripts/serve-test-repos.sh -d "{{dir}}" -p "{{port}}"

# Serve test repositories in background mode
# Usage: just serve-test-repos-background [directory] [port]
serve-test-repos-background dir="dist/test-repos" port="8080":
    ./scripts/serve-test-repos.sh -d "{{dir}}" -p "{{port}}" --background

# Stop background test repository server
stop-test-repos-server:
    ./scripts/serve-test-repos.sh --stop

# Check test repository server status
test-repos-server-status:
    ./scripts/serve-test-repos.sh --status

# Verify install.sh end-to-end on a specific distro
# Requires test repository server to be running (use serve-test-repos-background first)
# Usage: just verify-install-script-e2e ubuntu:24.04
# Usage: just verify-install-script-e2e fedora:41
# Usage: just verify-install-script-e2e archlinux:latest
# Usage: just verify-install-script-e2e alpine:latest
verify-install-script-e2e distro repo_url="http://host.docker.internal:8080":
    ./scripts/verify-install-script-e2e.sh --repo-url "{{repo_url}}" "{{distro}}"

# Verify install.sh end-to-end on all supported distros
# Requires test repository server to be running
verify-install-script-e2e-all repo_url="http://host.docker.internal:8080":
    ./scripts/verify-install-script-e2e.sh --test-all --repo-url "{{repo_url}}"

# All-in-one install.sh E2E test
# Builds test repos, starts server, tests on a single distro, stops server
# Usage: just test-install-script-e2e ubuntu:24.04
test-install-script-e2e distro="ubuntu:24.04":
    ./scripts/test-install-script-e2e.sh "{{distro}}"

# ============================================================================
# Admin API Docker image (requires Nix; Linux builder needed for full build)
# ============================================================================
# The end-user image ghcr.io/agent-harbor/agent-harbor is discontinued, and its
# recipes are gone (specs/Packaging.md, "Discontinued: the Docker image").

# Build Admin API Docker image via Nix (outputs a tarball)
build-docker-admin-api:
    {{nix}} build .#docker-image-admin-api -o result-docker-admin-api
    @echo "Admin API Docker image built: result-docker-admin-api"
    @echo "Load with: docker load < result-docker-admin-api"

# --- WebUI embed (delegates to scripts/) ------------------------------------

# Build the WebUI CSR client bundle and git-add it so the Nix flake embeds it.
build-webui-csr-embed:
    ./scripts/build-webui-csr-embed.sh

# Repin the WebUI dependency fingerprint and fixed-output Yarn cache together
# (nix/webui-csr.nix) after a manifest, yarn.lock or platform-pin change. The
# `webui-deps-pin` pre-push hook refuses a push that needs this.
repin-webui-deps:
    ./scripts/repin-webui-deps.sh

# Verify the embedded WebUI bundle exists and is usable. Use as a release/deploy
# preflight before building or pinning an `agent-harbor` revision that a hosted
# deployment will serve. Fails loudly instead of shipping a WebUI-less binary.
verify-webui-embed:
    ./scripts/verify-webui-embed.sh

# Prove a built/installed `ah` binary actually SERVES the embedded WebUI (not the
# "WebUI not available" fallback). This is the per-artifact post-build/post-install
# proof used across packaging channels. Pass the path to the binary to check.
verify-webui-served binary="result-ah-portable/bin/ah":
    ./scripts/assert-ah-webui-embedded.sh "{{binary}}"

# Build and load the Admin API Docker image into the local Docker daemon
load-docker-admin-api: build-docker-admin-api
    docker load < result-docker-admin-api
    @echo "Admin API Docker image loaded. Run with:"
    @echo "  docker run --rm -e DATABASE_URL=... -p 3001:3001 ghcr.io/blocksense-network/ah-admin-api:latest"

# Push Admin API Docker image to GHCR (requires authentication)
# Usage: just push-docker-admin-api <version>
push-docker-admin-api version:
    ./scripts/push-docker-admin-api.sh "{{version}}"

# ============================================================================
# Binary and Package Size Metrics
# ============================================================================
# Collect size metrics for binaries and packages using github-action-benchmark
# format. These targets are useful for local testing before CI runs.
#
# Output is JSON in customSmallerIsBetter format for github-action-benchmark.

# Collect binary size metrics for release binaries
# Outputs JSON to stdout, redirect to file for github-action-benchmark
# Usage: just collect-binary-sizes > binary-sizes.json
collect-binary-sizes:
    ./scripts/collect-size-metrics.sh --binaries

# Collect package size metrics for distribution packages
# Outputs JSON to stdout, redirect to file for github-action-benchmark
# Usage: just collect-package-sizes > package-sizes.json
collect-package-sizes:
    ./scripts/collect-size-metrics.sh --packages

# Build release binaries and collect their sizes
# Combines build and metrics collection for convenience
build-and-measure-binaries:
    cargo build --release -p ah-cli -p agentharborfs-fuse -p ah-fs-snapshots-daemon -p sbx-helper
    ./scripts/collect-size-metrics.sh --binaries

# ============================================================================
# Portable agentharborfs-fuse Binary
# ============================================================================
# Build a standalone agentharborfs-fuse binary that works on any x86_64 Linux system
# without requiring the Nix store. The binary is patched to use the system
# dynamic linker (/lib64/ld-linux-x86-64.so.2) and has no Nix store rpath.
#
# The binary has minimal runtime dependencies (just glibc and libgcc_s) which
# are present on all standard Linux distributions.
#
# Usage:
#   just build-portable-agentharborfs-fuse
#   ./result/bin/agentharborfs-fuse --version
#
# Verification:
#   just verify-portable-agentharborfs-fuse
#   # Tests the binary in an Ubuntu container without Nix

# Build portable agentharborfs-fuse binary via Nix (Linux only)
build-portable-agentharborfs-fuse:
    {{nix}} build .#agentharborfs-fuse-portable -o result-agentharborfs-fuse-portable
    @echo "Portable agentharborfs-fuse binary built: result-agentharborfs-fuse-portable/bin/agentharborfs-fuse"
    @echo "Test with: ./result-agentharborfs-fuse-portable/bin/agentharborfs-fuse --version"

# Verify portable agentharborfs-fuse binary works on Ubuntu (without Nix)
# Runs verification in an Ubuntu 24.04 container to ensure portability
verify-portable-agentharborfs-fuse binary_path="result-agentharborfs-fuse-portable":
    ./scripts/verify-portable-agentharborfs-fuse.sh "{{binary_path}}"

# ============================================================================
# Portable ah CLI Binary
# ============================================================================
# Build a standalone ah CLI binary that works on any x86_64 Linux system
# without requiring the Nix store.
#
# The binary is a fully static musl build with libseccomp and OpenSSL
# statically linked — no bundled shared libraries are needed.
#
# The package structure:
#   ah-portable/
#     bin/ah - The fully static CLI binary
#
# No runtime dependencies required (everything is statically linked).
#
# Usage:
#   just build-portable-ah
#   ./result-ah-portable/bin/ah --version
#
# Verification:
#   just verify-portable-ah
#   # Tests the binary in an Ubuntu container without Nix

# Build portable ah CLI binary via musl static linking in Nix (Linux only).
# AH_BUILD_CHANNEL=release (the release jobs) builds `.#ah-portable-release`;
# see scripts/build-channel-output.sh.
build-portable-ah:
    ./scripts/build-channel-output.sh ah-portable result-ah-portable
    @echo "Portable ah binary built: result-ah-portable/bin/ah"
    @echo "Test with: ./result-ah-portable/bin/ah --version"

# Verify portable ah binary works on Ubuntu (without Nix)
# Runs verification in an Ubuntu 24.04 container to ensure portability
verify-portable-ah binary_path="result-ah-portable":
    ./scripts/verify-portable-ah.sh "{{binary_path}}"

# ============================================================================
# Portable ah-fs-snapshots-daemon Binary
# ============================================================================
# Build a standalone ah-fs-snapshots-daemon binary that works on any x86_64
# Linux system without requiring the Nix store.
#
# The binary is a fully static musl build with libseccomp and OpenSSL
# statically linked — no bundled shared libraries are needed.
#
# The package structure:
#   ah-fs-snapshots-daemon-portable/
#     bin/ah-fs-snapshots-daemon - The fully static daemon binary
#
# No runtime dependencies required (everything is statically linked).
#
# Usage:
#   just build-portable-ah-fs-snapshots-daemon
#   ./result-ah-fs-snapshots-daemon-portable/bin/ah-fs-snapshots-daemon --version
#
# Verification:
#   just verify-portable-ah-fs-snapshots-daemon
#   # Tests the binary in an Ubuntu container without Nix

# The bundled oq (static musl, the org-query pin of Cargo.lock) for the portable
# tarballs; `ah` finds it beside itself and names it in AH_OQ_BIN.
build-portable-oq:
    {{nix}} build .#oq-portable -o result-oq-portable
    @echo "Portable oq binary built: result-oq-portable/bin/oq"

# The built-in SaaS connector server (static musl, without the test-only
# `test-hooks` feature) for the portable tarballs. The Connector Tool Gateway
# starts it only from beside `ah` (decision S,
# specs/Department-SaaS-Connectors.md § The connector server).
build-portable-ah-mcp-connector:
    {{nix}} build .#ah-mcp-connector-portable -o result-ah-mcp-connector-portable
    @echo "Portable ah-mcp-connector binary built: result-ah-mcp-connector-portable/bin/ah-mcp-connector"

# The capture proxy (static musl, the build the native packages ship) for the
# portable tarball: `ah agent start` looks for it beside its own executable,
# and the agent-harbor/nixpkgs package installs it from there (IS-M2).
# AH_BUILD_CHANNEL=release builds its `-release` output.
build-portable-llm-api-proxy:
    ./scripts/build-channel-output.sh llm-api-proxy-portable result-llm-api-proxy-portable
    @echo "Portable llm-api-proxy binary built: result-llm-api-proxy-portable/bin/llm-api-proxy"

# The shipped connector server is a production build: it refuses the test-only
# `fixture` connector and lists no test connector (decision S).
verify-portable-ah-mcp-connector binary_path="result-ah-mcp-connector-portable/bin/ah-mcp-connector":
    ./scripts/verify-package-completeness.sh --connector-server "{{binary_path}}"

# Build portable ah-fs-snapshots-daemon binary via musl static linking in Nix (Linux only).
# AH_BUILD_CHANNEL=release builds its `-release` output.
build-portable-ah-fs-snapshots-daemon:
    ./scripts/build-channel-output.sh ah-fs-snapshots-daemon-portable result-ah-fs-snapshots-daemon-portable
    @echo "Portable ah-fs-snapshots-daemon binary built: result-ah-fs-snapshots-daemon-portable/bin/ah-fs-snapshots-daemon"
    @echo "Test with: ./result-ah-fs-snapshots-daemon-portable/bin/ah-fs-snapshots-daemon --version"

# Verify portable ah-fs-snapshots-daemon binary works on Ubuntu (without Nix)
# Runs verification in an Ubuntu 24.04 container to ensure portability
verify-portable-ah-fs-snapshots-daemon binary_path="result-ah-fs-snapshots-daemon-portable":
    ./scripts/verify-portable-ah-fs-snapshots-daemon.sh "{{binary_path}}"

# Build portable agentharborfs-daemon binary for native Linux packages and tarballs
build-portable-agentharborfs-daemon:
    {{nix}} build .#agentharborfs-daemon-portable -o result-agentharborfs-daemon-portable
    @echo "Portable agentharborfs-daemon binary built: result-agentharborfs-daemon-portable/bin/agentharborfs-daemon"

# Build portable AgentHarborFS interpose shim shared library for native Linux packages and tarballs
build-portable-agentharborfs-interpose-shim:
    {{nix}} build .#agentharborfs-interpose-shim-portable -o result-agentharborfs-interpose-shim-portable
    @echo "Portable AgentHarborFS interpose shim built: result-agentharborfs-interpose-shim-portable/lib/libagentharborfs_interpose_shim.so"

# ============================================================================
# Portable AI Tools (M16/M17)
# ============================================================================
# Verify portable AI tool binaries (codex, codex-acp, claude-code-acp) work
# on various Linux distributions without Nix.
#
# Build:
#   nix build .#ai-coding-agents-portable -o result-ai-coding-agents-portable
#
# Verification:
#   just verify-portable-ai-tools              # Test on Ubuntu 24.04
#   just verify-portable-ai-tools-all-distros  # Test on all supported distros

# Build portable AI tools package
build-portable-ai-tools:
    {{nix}} build .#ai-coding-agents-portable -o result-ai-coding-agents-portable

# Verify portable AI tools work on Ubuntu 24.04 (without Nix)
verify-portable-ai-tools package_path="result-ai-coding-agents-portable":
    ./scripts/verify-portable-ai-tools.sh "{{package_path}}"

# Verify portable AI tools work on all supported distributions
# Tests on: Ubuntu 24.04, 22.04, 20.04, Debian 12, 11, Fedora 40, 39
verify-portable-ai-tools-all-distros package_path="result-ai-coding-agents-portable":
    ./scripts/verify-portable-ai-tools.sh --all-distros "{{package_path}}"

# Verify portable AI tools on a specific distribution
# Usage: just verify-portable-ai-tools-distro ubuntu-20.04
verify-portable-ai-tools-distro distro package_path="result-ai-coding-agents-portable":
    ./scripts/verify-portable-ai-tools.sh --distro "{{distro}}" "{{package_path}}"

# Verify all portable binaries on all distributions (comprehensive test)
verify-portable-all-distros:
    @echo "Testing all portable binaries on multiple distributions..."
    @echo ""
    @echo "=== Agent Harbor Core Binaries ==="
    ./scripts/verify-portable-agentharborfs-fuse.sh
    ./scripts/verify-portable-ah.sh
    ./scripts/verify-portable-ah-fs-snapshots-daemon.sh
    @echo ""
    @echo "=== AI Tools (all distros) ==="
    ./scripts/verify-portable-ai-tools.sh --all-distros
    @echo ""
    @echo "All portable binary verification complete."

# ============================================================================
# Package Dependency Verification (M25)
# ============================================================================
# Verify that all ELF binaries in Linux packages have no /nix/store references.
# This ensures packages are truly portable and can run on systems without Nix.
#
# Supported package formats: .deb, .rpm, .pkg.tar.zst, .apk, .tar.gz
#
# Usage:
#   just verify-package-deps dist/agent-harbor_1.0.0_amd64.deb
#   just verify-package-deps-all dist/
#   just verify-package-deps-static dist/agent-harbor-static-1.0.0-x86_64-linux.tar.gz

# Verify a single package has no /nix/store dependencies
verify-package-deps package_path:
    ./scripts/verify-package-deps.sh "{{package_path}}"

# Verify all packages in a directory have no /nix/store dependencies
verify-package-deps-all package_dir="dist":
    ./scripts/verify-package-deps.sh --all "{{package_dir}}"

# Verify a static/musl package and ensure binaries are statically linked
verify-package-deps-static package_path:
    ./scripts/verify-package-deps.sh --check-static "{{package_path}}"

# Verify package dependencies with verbose output
verify-package-deps-verbose package_path:
    ./scripts/verify-package-deps.sh --verbose "{{package_path}}"

# ============================================================================
# Musl Static Builds (Experimental)
# ============================================================================
# Fully static binaries built with musl libc. These have no runtime
# dependencies and work on any Linux distribution regardless of glibc version.
#
# Pros:
#   - Works on any Linux distribution (no glibc version requirements)
#   - Truly portable - single binary, no dependencies
#   - Works in minimal containers (Alpine, scratch)
#
# Cons:
#   - Larger binary sizes (statically linked C library)
#   - Some features may not work (e.g., NSS for DNS resolution)
#   - Longer build times

# Build musl-static agentharborfs-fuse binary
build-musl-agentharborfs-fuse:
    {{nix}} build .#agentharborfs-fuse-musl -o result-agentharborfs-fuse-musl
    @echo "Musl static agentharborfs-fuse built: result-agentharborfs-fuse-musl/bin/agentharborfs-fuse"
    @file result-agentharborfs-fuse-musl/bin/agentharborfs-fuse
    @ls -lh result-agentharborfs-fuse-musl/bin/agentharborfs-fuse

# Build musl-static ah CLI binary. AH_BUILD_CHANNEL=release builds
# `.#ah-musl-release`; see scripts/build-channel-output.sh.
build-musl-ah:
    ./scripts/build-channel-output.sh ah-musl result-ah-musl
    @echo "Musl static ah built: result-ah-musl/bin/ah"
    @file result-ah-musl/bin/ah
    @ls -lh result-ah-musl/bin/ah

# Build all musl static binaries
build-musl-all: build-musl-agentharborfs-fuse build-musl-ah
    @echo "All musl static binaries built."

# Verify musl binary works on Alpine (minimal musl-based distro)
verify-musl-alpine binary_path="result-ah-musl":
    @echo "Testing musl binary on Alpine Linux..."
    docker run --rm \
        -v "$(pwd)/{{binary_path}}:/test/bin:ro" \
        alpine:latest \
        sh -c ' \
            echo "=== Alpine Linux Test ===" && \
            echo "" && \
            echo "Testing binary..." && \
            file /test/bin/bin/* && \
            echo "" && \
            echo "Library dependencies:" && \
            ldd /test/bin/bin/* 2>&1 || echo "(static binary - no dependencies)" && \
            echo "" && \
            echo "Executing binary..." && \
            /test/bin/bin/ah --version 2>&1 || /test/bin/bin/agentharborfs-fuse --version 2>&1 || echo "Execution test complete" \
        '

# Compare portable build sizes (glibc patchelf vs musl static)
compare-portable-sizes:
    ./scripts/compare-portable-builds.sh --build

# ============================================================================
# Electron Linux Desktop Application (M14)
# ============================================================================
# Build Electron-based desktop application for Linux distributions.
# Produces AppImage, .deb, and .rpm packages with proper desktop integration.
#
# The Electron app launches `ah webui` and displays it in a native window.
# See electron-app/electron-builder.yml for build configuration.
#
# Prerequisites:
#   - Node.js 18+ and yarn
#   - On Linux: Build runs natively
#   - On macOS/Windows: Cross-compilation to Linux (requires Docker for some targets)

# The electron-builder AppImage toolset that carries our type2-runtime, the one
# with the teardown fix (nix/appimage-runtime.nix; specs/Packaging.md § "The
# AppImage runtime and the electron-builder toolset"). Built and kept as a GC
# root at .result/appimage-toolset by `build-appimage-toolset`; every Linux
# electron-builder recipe passes its store path as APPIMAGE_TOOLS_PATH, and
# beforePack.cjs refuses a Linux build without it.
appimage-toolset-link := root-dir / ".result/appimage-toolset"

# The environment of every Linux electron-builder run:
#   APPIMAGE_TOOLS_PATH        - our AppImage toolset (runtime, mksquashfs, lib/)
#   USE_SYSTEM_FPM=true        - system fpm (pkgs.fpm)
#   ELECTRON_BUILDER_7ZIP_PATH - system 7za (pkgs.p7zip), should a target need it
electron-builder-linux-env := 'APPIMAGE_TOOLS_PATH="$(readlink -f "' + appimage-toolset-link + '")" USE_SYSTEM_FPM=true ELECTRON_BUILDER_7ZIP_PATH="$(command -v 7za)"'

# electron-builder's name for the build host's architecture.
host-electron-arch := if arch() == "aarch64" { "arm64" } else { "x64" }

# Build our AppImage toolset and keep it as a GC root (see above).
build-appimage-toolset:
    nix build "{{root-dir}}#appimage-toolset" --out-link "{{appimage-toolset-link}}"
    python3 "{{root-dir}}/scripts/appimage-toolset.py" verify-toolset "$(readlink -f "{{appimage-toolset-link}}")"

# The post-build check: the AppImage of <arch> that electron-builder wrote
# starts with exactly our toolset's runtime (refuses the stock runtime).
verify-electron-linux-appimage-runtime arch:
    python3 "{{root-dir}}/scripts/appimage-toolset.py" verify-release \
      "{{root-dir}}/electron-app/release/$(node -p "require('{{root-dir}}/electron-app/package.json').version")" \
      --toolset "$(readlink -f "{{appimage-toolset-link}}")" --arch "{{arch}}"

# Build the Electron app's Linux AppImage for both architectures, its only Linux
# target (BPP-M2p: the nFPM agent-harbor package is the .deb/.rpm/Arch/.apk)
# Includes building CLI binaries for both architectures
# Output: electron-app/release/<version>/
# The tools electron-builder 26 would otherwise download, which are dynamically
# linked and do not run on NixOS, come from the dev shell or our toolset
# instead (see `electron-builder-linux-env` above).
build-electron-linux: electron-build-webui stage-ah-lib-runtime build-cli-linux build-appimage-toolset
    @echo "Building Electron app for Linux (all targets)..."
    cd electron-app && {{electron-builder-linux-env}} yarn electron-builder --publish never --linux
    just verify-electron-linux-appimage-runtime x64
    just verify-electron-linux-appimage-runtime arm64
    @echo "Linux AppImages built in electron-app/release/"

# Build Electron AppImage only (includes CLI binary build)
build-electron-linux-appimage: electron-build-webui stage-ah-lib-runtime build-cli-linux build-appimage-toolset
    @echo "Building Electron AppImage..."
    cd electron-app && {{electron-builder-linux-env}} yarn electron-builder --publish never --linux AppImage
    just verify-electron-linux-appimage-runtime {{host-electron-arch}}
    @echo "AppImage built in electron-app/release/"

# Build Electron for Linux x64 (the AppImage, and the linux-unpacked tree the nFPM agent-harbor carries)
# The tools electron-builder 26 would otherwise download, which are dynamically
# linked and do not run on NixOS, come from the dev shell or our toolset
# instead (see `electron-builder-linux-env` above).
#
# No Cargo build (BPP-M2m): electron-builder bundles
# target/x86_64-unknown-linux-gnu/release/{ah,ah-fs-snapshots-daemon,
# ah-mcp-connector,llm-api-proxy,oq} into the app's resources/cli/, and every one
# of them is staged below from the portable musl-static Nix outputs (the same ones
# shipped as /usr/bin/ah), so the bundled CLI is self-contained on any distro and
# passes the unified package's M25 portability gate. A glibc `cargo build` of
# them (`build-cli-linux-x64`, linked against the Nix glibc) was overwritten
# unused, after 1 h 25 m and 2 h 30 m in the two jobs that ran it in release
# dry run 44049785248. The
# Background Process is staged alone from its portable Nix output. Build the
# glibc binaries with `just build-cli-linux-x64` when you need them.
build-electron-linux-x64: electron-build-webui stage-ah-lib-runtime build-appimage-toolset
    @echo "Building Electron app for Linux x64 (AppImage)..."
    bash "{{root-dir}}/scripts/stage-linux-cli-binaries.sh" x64 --background-only
    @echo "Staging the portable musl-static CLI binaries for the Electron bundle..."
    just stage-electron-linux-portable-cli-x64
    @echo "Compiling Electron main process and preload scripts..."
    # build:dev is the complete build every release target runs: the shared
    # libraries first (the main process bundles @agent-harbor/webui-shared), then
    # the main process, both preloads and the onboarding and Health renderers.
    cd electron-app && yarn build:dev
    # Explicit formats keep CLI architecture selection authoritative; a bare
    # --linux lets the YAML target list re-add every configured architecture.
    cd electron-app && {{electron-builder-linux-env}} yarn electron-builder --publish never --linux AppImage --x64
    just verify-electron-linux-appimage-runtime x64
    @echo "Linux x64 packages built in electron-app/release/"

# Inspect or stage the exact portable outputs consumed by the x64 installer.
[positional-arguments]
stage-electron-linux-portable-cli-x64 *args:
    @"{{root-dir}}/scripts/stage-electron-linux-portable-cli.sh" "$@"

# The hand-over of the Electron Linux x64 app from the release job that builds
# it to the Linux packages job (BPP-M2m; specs/Packaging.md § "WebUI embedding
# and verification", Build contract; scripts/electron-linux-app-artifact.py).
#
# Record the release CLI derivations the app will carry. Run on a clean tree,
# before `build-electron-linux-x64`: the release outputs refuse a dirty tree at
# evaluation, so they are recorded before the build writes anything.
record-electron-linux-x64-derivations output:
    python3 "{{root-dir}}/scripts/electron-linux-app-artifact.py" derivations --output "{{output}}"

# Pack electron-app/release/<version>/linux-unpacked as the electron-linux-x64-app
# artifact (tar archive and manifest) in <output-dir>.
pack-electron-linux-x64-app derivations output-dir:
    python3 "{{root-dir}}/scripts/electron-linux-app-artifact.py" pack --derivations "{{derivations}}" --output-dir "{{output-dir}}"

# Check the electron-linux-x64-app artifact in <artifact-dir> against this
# checkout (archive digest, commit, version, a fresh evaluation of the
# derivations: clean tree, before any WebUI embed), then unpack the app at
# electron-app/release/<version>/linux-unpacked, and copy its resources/cli/
# binaries, checked against the manifest, to <cli-dir> (which must not exist)
# for the nFPM packages' AH_CLI_PAYLOAD_DIR.
unpack-electron-linux-x64-app artifact-dir cli-dir:
    python3 "{{root-dir}}/scripts/electron-linux-app-artifact.py" unpack --artifact-dir "{{artifact-dir}}" --cli-dir "{{cli-dir}}"

# Refuse a unified agent-harbor .deb, .rpm, .apk or Arch package in <dist> whose
# Electron tree is not the app the manifest describes.
verify-unified-electron-app manifest dist="dist":
    python3 "{{root-dir}}/scripts/electron-linux-app-artifact.py" verify-unified --manifest "{{manifest}}" --dist "{{dist}}"

# The hand-over's own tests (real tar, unpack and nfpm packages).
test-electron-linux-app-artifact:
    @python3 "{{root-dir}}/tests/electron_linux_app_artifact_test.py"

# Build Electron for Linux arm64 (the AppImage)
# The tools electron-builder 26 would otherwise download, which are dynamically
# linked and do not run on NixOS, come from the dev shell or our toolset
# instead (see `electron-builder-linux-env` above).
build-electron-linux-arm64: electron-build-webui stage-ah-lib-runtime build-cli-linux-arm64 build-appimage-toolset
    @echo "Building Electron app for Linux arm64 (AppImage)..."
    @echo "Compiling Electron main process and preload scripts..."
    # build:dev is the complete build every release target runs: the shared
    # libraries first (the main process bundles @agent-harbor/webui-shared), then
    # the main process, both preloads and the onboarding and Health renderers.
    cd electron-app && yarn build:dev
    cd electron-app && {{electron-builder-linux-env}} yarn electron-builder --publish never --linux AppImage --arm64
    just verify-electron-linux-appimage-runtime arm64
    @echo "Linux arm64 packages built in electron-app/release/"

# Build Electron for Linux without building CLI binaries
# Use this if you've already built CLI binaries separately
build-electron-linux-skip-cli: electron-build-webui stage-ah-lib-runtime build-appimage-toolset
    @echo "Checking for pre-built CLI binaries..."
    @test -f target/x86_64-unknown-linux-gnu/release/ah || (echo "Missing: target/x86_64-unknown-linux-gnu/release/ah" && exit 1)
    @test -f target/aarch64-unknown-linux-gnu/release/ah || (echo "Missing: target/aarch64-unknown-linux-gnu/release/ah" && exit 1)
    @echo "Building Electron app for Linux (all targets)..."
    cd electron-app && {{electron-builder-linux-env}} yarn electron-builder --publish never --linux
    just verify-electron-linux-appimage-runtime x64
    just verify-electron-linux-appimage-runtime arm64
    @echo "Linux AppImages built in electron-app/release/"

# Verify Electron Linux packages install and run correctly
# Usage: just verify-electron-linux [path-to-package]
# If no path is given, looks in electron-app/release/
verify-electron-linux path="":
    ./scripts/verify-electron-linux.sh "{{path}}"

# Install and start the nFPM agent-harbor .deb (with its components) in Ubuntu 24.04
verify-electron-deb path="":
    ./scripts/verify-electron-linux.sh --deb "{{path}}"

# Install and start the nFPM agent-harbor .rpm (with its components) in Fedora 40
verify-electron-rpm path="":
    ./scripts/verify-electron-linux.sh --rpm "{{path}}"

# Verify Electron AppImage specifically
verify-electron-appimage path="":
    ./scripts/verify-electron-linux.sh --appimage "{{path}}"

# ============================================================================
# CLI Binary Build Targets for Electron Packaging
# ============================================================================
# These targets build the CLI binaries that are bundled into the Electron app.
# electron-builder expects these binaries at specific paths (see electron-builder.yml).
#
# For macOS: Builds separate binaries for arm64 and x64 (electron-builder handles universal)
# For Linux: Builds separate binaries for x64 and arm64
# For Windows: Builds x64 binaries with .exe suffix

# Build CLI binaries for macOS (both architectures for universal Electron app)
# Output: target/{aarch64,x86_64}-apple-darwin/release/{ah,ah-background,ah-fs-snapshots-daemon,llm-api-proxy}
#
# ah-background is built by a cargo invocation of its own. Cargo unifies the
# features of every package selected in one build, and ah-cli turns on
# ah-semantic-index (fastembed, ONNX Runtime) in crates ah-background shares
# with it (ah-server -> ah-rest-server). Built together, ah-background links
# @rpath/libonnxruntime with an LC_RPATH into /nix/store: in a DMG it fails to
# load on any Mac without that store path, and under the hardened runtime even
# with it (library validation rejects the differently signed dylib). Built
# alone it links only system libraries, as the Nix-built app's does
# (specs/Packaging.md, "Nix-Built macOS App"), and
# scripts/check-macos-background-process.py fails a release where it does not.
#
# Build CLI binaries for the current macOS architecture
build-cli-darwin-current-arch:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-cli-darwin-current-arch requires macOS"; \
        exit 1; \
    fi
    @ARCH="$(uname -m)"; \
    if [ "$ARCH" = "arm64" ]; then \
        TRIPLE="aarch64-apple-darwin"; \
    elif [ "$ARCH" = "x86_64" ]; then \
        TRIPLE="x86_64-apple-darwin"; \
    else \
        echo "Error: unsupported architecture: $ARCH"; \
        exit 1; \
    fi; \
    set -e; \
    echo "Building CLI binaries for macOS $ARCH ($TRIPLE)..."; \
    cargo build --release --target "$TRIPLE" --package ah-cli --package ah-fs-snapshots-daemon --package llm-api-proxy --package ah-mcp-connector; \
    cargo build --release --target "$TRIPLE" --package ah-background; \
    python3 ./scripts/build-oq-from-cargo-lock.py --target "$TRIPLE"; \
    ./scripts/stage-darwin-cli-binaries.sh "$TRIPLE"

# Build CLI binaries for both macOS architectures (arm64 + x64)
build-cli-darwin-universal:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-cli-darwin-universal requires macOS"; \
        exit 1; \
    fi
    @echo "Building CLI binaries for macOS arm64..."
    cargo build --release --target aarch64-apple-darwin --package ah-cli --package ah-fs-snapshots-daemon --package llm-api-proxy --package ah-mcp-connector
    cargo build --release --target aarch64-apple-darwin --package ah-background
    python3 ./scripts/build-oq-from-cargo-lock.py --target aarch64-apple-darwin
    ./scripts/stage-darwin-cli-binaries.sh aarch64-apple-darwin
    @echo "Building CLI binaries for macOS x64..."
    cargo build --release --target x86_64-apple-darwin --package ah-cli --package ah-fs-snapshots-daemon --package llm-api-proxy --package ah-mcp-connector
    cargo build --release --target x86_64-apple-darwin --package ah-background
    python3 ./scripts/build-oq-from-cargo-lock.py --target x86_64-apple-darwin
    ./scripts/stage-darwin-cli-binaries.sh x86_64-apple-darwin

# Build CLI binaries for macOS arm64 only
build-cli-darwin-arm64:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-cli-darwin-arm64 requires macOS"; \
        exit 1; \
    fi
    cargo build --release --target aarch64-apple-darwin --package ah-cli --package ah-fs-snapshots-daemon --package llm-api-proxy --package ah-mcp-connector
    cargo build --release --target aarch64-apple-darwin --package ah-background
    python3 ./scripts/build-oq-from-cargo-lock.py --target aarch64-apple-darwin
    ./scripts/stage-darwin-cli-binaries.sh aarch64-apple-darwin

# Build CLI binaries for macOS x64 only
build-cli-darwin-x64:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-cli-darwin-x64 requires macOS"; \
        exit 1; \
    fi
    cargo build --release --target x86_64-apple-darwin --package ah-cli --package ah-fs-snapshots-daemon --package llm-api-proxy --package ah-mcp-connector
    cargo build --release --target x86_64-apple-darwin --package ah-background
    python3 ./scripts/build-oq-from-cargo-lock.py --target x86_64-apple-darwin
    ./scripts/stage-darwin-cli-binaries.sh x86_64-apple-darwin

# Build AI agent binaries for macOS Electron packaging
# These binaries (codex, codex-acp, claude-code-acp) come from external Nix flake
# inputs, not from Cargo. Each `nix build` invocation produces binaries for the
# host architecture only. To produce a true universal (fat) build you would need
# to build on both arm64 and x64 hosts and combine the outputs.
#
# This target builds for the CURRENT architecture and stages the executables into
# the target/<triple>/release/ directory where electron-builder.yml expects them,
# through scripts/stage-macos-ai-agents.sh: `codex` is the executable the Nix
# wrapper runs (the wrapper itself execs a /nix/store path), shipped with the
# `codex-code-mode-host` Code Mode needs beside it.
#
# For CI universal builds:
#   Run this target once on an arm64 host and once on an x64 host, or use
#   cross-compilation support if available in the upstream flake inputs.
#
# claude-code-acp is a launcher that runs the adapter's JS on the node on PATH
# (until ah-node, AHE-M3); the JS and the pinned Claude Code it runs are staged
# in claude-code-acp-runtime/ beside it (specs/Packaging.md PKG-AREQ11 and
# "Bundled AI agents").
#
# Output: target/<current-triple>/release/{codex,codex-code-mode-host,codex-acp,claude-code-acp,claude-code-acp-runtime/}
build-ai-agents-darwin:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-ai-agents-darwin requires macOS"; \
        exit 1; \
    fi
    @# Determine the Rust target triple for the current architecture
    @ARCH="$(uname -m)"; \
    if [ "$ARCH" = "arm64" ]; then \
        TRIPLE="aarch64-apple-darwin"; \
    elif [ "$ARCH" = "x86_64" ]; then \
        TRIPLE="x86_64-apple-darwin"; \
    else \
        echo "Error: unsupported architecture: $ARCH"; \
        exit 1; \
    fi; \
    echo "Building AI agent binaries for macOS ($TRIPLE) via Nix..."; \
    echo "Building ai-coding-agents package..."; \
    source "{{root-dir}}/scripts/lib/nix-gc-roots.sh"; \
    ah_nix_gc_roots_begin; \
    if ! NIX_OUT=$(ah_nix_build_rooted ai-coding-agents .#ai-coding-agents); then \
        echo "Error: nix build .#ai-coding-agents failed"; \
        exit 1; \
    elif [ -z "$NIX_OUT" ]; then \
        echo "Error: nix build .#ai-coding-agents produced no output path"; \
        exit 1; \
    fi; \
    echo "Nix output: $NIX_OUT"; \
    TARGET_DIR="target/$TRIPLE/release"; \
    ./scripts/stage-macos-ai-agents.sh "$NIX_OUT" "$TARGET_DIR" || exit 1; \
    echo "Fixing /nix/store dylib references..."; \
    for BIN in codex codex-code-mode-host codex-acp claude-code-acp-runtime/claude; do \
        if [ -f "$TARGET_DIR/$BIN" ]; then \
            ./scripts/fix-macos-nix-refs.sh "$TARGET_DIR/$BIN"; \
        fi; \
    done; \
    echo "AI agent binaries for $TRIPLE:"; \
    ls -lh "$TARGET_DIR/codex" "$TARGET_DIR/codex-code-mode-host" "$TARGET_DIR/codex-acp" "$TARGET_DIR/claude-code-acp" "$TARGET_DIR/claude-code-acp-runtime/claude" 2>/dev/null || true

# Build CLI binaries for Linux (both architectures)
# Note: Cross-compilation from macOS requires appropriate toolchains
# Output: target/{x86_64,aarch64}-unknown-linux-gnu/release/{ah,ah-fs-snapshots-daemon,ah-mcp-connector,llm-api-proxy,oq}
# (oq at Cargo.lock's org-query pin, scripts/build-oq-from-cargo-lock.py;
# ah-mcp-connector, the built-in SaaS connector server, beside ah: decision S)
build-cli-linux: build-cli-linux-x64 build-cli-linux-arm64

# Build CLI binaries for Linux x64 only
build-cli-linux-x64:
    # Only the binaries stage-linux-cli-binaries.sh ships (oq is built by its own
    # script below). `--package` alone also builds every other binary of those
    # packages: ah-cli's probes, ah-fs-snapshots-daemonctl and llm-api-proxy's
    # capture-agent-request-fixtures and probes. Nothing ships them, and linking
    # them on a Linux arm64 guest failed with `Argument list too long` (release
    # dry run 45768959783). tests/release_cli_build_bins_test.py keeps this list
    # equal to the staged one.
    cargo build --release --target x86_64-unknown-linux-gnu --package ah-cli --package ah-fs-snapshots-daemon --package llm-api-proxy --package ah-mcp-connector --bin ah --bin ah-fs-snapshots-daemon --bin llm-api-proxy --bin ah-mcp-connector
    python3 "{{root-dir}}/scripts/build-oq-from-cargo-lock.py" --target x86_64-unknown-linux-gnu
    bash "{{root-dir}}/scripts/stage-linux-cli-binaries.sh" x64

# Build CLI binaries for Linux arm64 only
build-cli-linux-arm64:
    # Only the binaries stage-linux-cli-binaries.sh ships (oq is built by its own
    # script below). `--package` alone also builds every other binary of those
    # packages: ah-cli's probes, ah-fs-snapshots-daemonctl and llm-api-proxy's
    # capture-agent-request-fixtures and probes. Nothing ships them, and linking
    # them on a Linux arm64 guest failed with `Argument list too long` (release
    # dry run 45768959783). tests/release_cli_build_bins_test.py keeps this list
    # equal to the staged one.
    cargo build --release --target aarch64-unknown-linux-gnu --package ah-cli --package ah-fs-snapshots-daemon --package llm-api-proxy --package ah-mcp-connector --bin ah --bin ah-fs-snapshots-daemon --bin llm-api-proxy --bin ah-mcp-connector
    python3 "{{root-dir}}/scripts/build-oq-from-cargo-lock.py" --target aarch64-unknown-linux-gnu
    bash "{{root-dir}}/scripts/stage-linux-cli-binaries.sh" arm64

# Type-check, without codegen, the Windows x64 CLI packages build-cli-windows-x64
# builds, with the same features and C toolchain environment. A crate that uses a
# Unix-only API outside a `#[cfg(unix)]` item fails here in minutes instead of
# after the WebUI and installer steps (resolved issue, in git history:
# issues/2026-11-20-ah-cli-does-not-compile-for-windows-ah-session-view-uses-the-unix-only-snapshots-daemon-client.org).
# `--release` matches the build's profile, so the build scripts' outputs (the
# vendored OpenSSL, whisper.cpp) are shared with the build that follows. Runs on
# a Windows host inside the dev environment.
check-cli-windows-x64:
    env {{ggml-portable-env-x64}} CC_x86_64_pc_windows_msvc=clang-cl CXX_x86_64_pc_windows_msvc=clang-cl CFLAGS_x86_64_pc_windows_msvc=--target=x86_64-pc-windows-msvc CXXFLAGS_x86_64_pc_windows_msvc=--target=x86_64-pc-windows-msvc cargo check --locked --release --target x86_64-pc-windows-msvc --package ah-cli --features ah-cli/voice --package ah-background --package agentharborfs-winfsp-host --package llm-api-proxy --package ah-sandbox-interpose-shim --package ah-mcp-connector --package ah-windows-updater --package ah-msi-guard

# Build CLI binaries for Windows x64
# Output: target/x86_64-pc-windows-msvc/release/
#   - ah.exe                           (CLI with embedded webui + voice)
#   - ah-background.exe                (resident tray and launcher process)
#   - agentharborfs-winfsp-host.exe          (AgentHarborFS WinFsp adapter host)
#   - llm-api-proxy.exe                (LLM API proxy)
#   - ah_sandbox_interpose_shim.dll    (sandbox interpose DLL — cdylib)
#   - oq.exe                           (Org query/schema CLI at Cargo.lock's org-query
#                                       pin; scripts/build-oq-from-cargo-lock.py)
#   - ah-mcp-connector.exe             (built-in SaaS connector server; the Connector
#                                       Tool Gateway starts it only from beside ah.exe)
#   - ah-update-helper.exe             (the Windows updater's helper, packaged in
#                                       resources\cli\; its feed is AH_WINDOWS_UPDATE_FEED,
#                                       scripts/windows-update-feed.sh in CI)
#   - ah_msi_guard.dll                 (the MSI's package guard custom actions; not
#                                       installed, the MSI's Binary table carries it)
# The interpose DLL is required for sandbox sessions per
# specs/Sandboxing/Local-Sandboxing-on-Windows.md §15 Components.
#
# `ah.exe` is built with `--features voice` (ah-cli `voice` = local-whisper +
# cloud-whisper + neural-vad-onnx) so the shipped CLI has offline + cloud STT
# and VAD compiled in. whisper.cpp (via whisper-rs) is built from source by the
# the dev env's LLVM 21 (libclang) + the MSVC toolchain repro.nim locates.
# `--features` only applies to ah-cli; the other three packages have no such
# feature, and cargo applies the flag to the package that defines it.
#
# ONNX Runtime is loaded by ah.exe at run time on Windows (`ort` load-dynamic;
# see crates/ah-semantic-index/Cargo.toml), so the build places Microsoft's
# pinned onnxruntime.dll, with its license and notices, beside ah.exe
# (scripts/provision-onnxruntime-windows.py); electron-builder.yml ships them.
# Stage Cargo outputs before provisioning: CARGO_TARGET_DIR may relocate the
# build tree, while electron-builder reads this repository's fixed target/ tree.
build-cli-windows-x64:
    env {{ggml-portable-env-x64}} CC_x86_64_pc_windows_msvc=clang-cl CXX_x86_64_pc_windows_msvc=clang-cl CFLAGS_x86_64_pc_windows_msvc=--target=x86_64-pc-windows-msvc CXXFLAGS_x86_64_pc_windows_msvc=--target=x86_64-pc-windows-msvc CARGO_PROFILE_RELEASE_CODEGEN_UNITS="${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-16}" cargo build --release --target x86_64-pc-windows-msvc --package ah-cli --features ah-cli/voice --package ah-background --package agentharborfs-winfsp-host --package llm-api-proxy --package ah-sandbox-interpose-shim --package ah-mcp-connector --package ah-windows-updater --package ah-msi-guard
    python3 "{{root-dir}}/scripts/build-oq-from-cargo-lock.py" --target x86_64-pc-windows-msvc
    python3 "{{root-dir}}/scripts/stage-windows-cli-binaries.py" --target x86_64-pc-windows-msvc
    python3 "{{root-dir}}/scripts/provision-onnxruntime-windows.py" --arch x64 --dest "{{root-dir}}/target/x86_64-pc-windows-msvc/release"

# Build CLI binaries for Windows arm64
# Output: target/aarch64-pc-windows-msvc/release/
#   - ah.exe                           (CLI with embedded webui + voice)
#   - ah-background.exe                (resident tray and launcher process)
#   - agentharborfs-winfsp-host.exe          (AgentHarborFS WinFsp adapter host)
#   - llm-api-proxy.exe                (LLM API proxy)
#   - ah_sandbox_interpose_shim.dll    (sandbox interpose DLL — cdylib)
#   - oq.exe                           (Org query/schema CLI; see build-cli-windows-x64)
#   - ah-mcp-connector.exe             (built-in SaaS connector server; see build-cli-windows-x64)
#   - ah-update-helper.exe, ah_msi_guard.dll (the updater; see build-cli-windows-x64)
build-cli-windows-arm64:
    env {{ggml-portable-env-arm64}} CC_aarch64_pc_windows_msvc=clang-cl CXX_aarch64_pc_windows_msvc=clang-cl CFLAGS_aarch64_pc_windows_msvc=--target=aarch64-pc-windows-msvc CXXFLAGS_aarch64_pc_windows_msvc=--target=aarch64-pc-windows-msvc CARGO_PROFILE_RELEASE_CODEGEN_UNITS="${CARGO_PROFILE_RELEASE_CODEGEN_UNITS:-16}" cargo build --release --target aarch64-pc-windows-msvc --package ah-cli --features ah-cli/voice --package ah-background --package agentharborfs-winfsp-host --package llm-api-proxy --package ah-sandbox-interpose-shim --package ah-mcp-connector --package ah-windows-updater --package ah-msi-guard
    python3 "{{root-dir}}/scripts/build-oq-from-cargo-lock.py" --target aarch64-pc-windows-msvc
    python3 "{{root-dir}}/scripts/stage-windows-cli-binaries.py" --target aarch64-pc-windows-msvc
    python3 "{{root-dir}}/scripts/provision-onnxruntime-windows.py" --arch arm64 --dest "{{root-dir}}/target/aarch64-pc-windows-msvc/release"

# ============================================================================
# Electron Windows Desktop Application
# ============================================================================
# Build Electron-based desktop application for Windows.
# Produces the MSI installer, the only Windows installer (MSI1 (b), Zahary
# Karadjov, 2026-11-25; specs/Packaging.md § Windows Packaging).
#
# The Electron app bundles:
#   - ah.exe (for spawning `ah webui` subprocess; voice features compiled in)
#   - agentharborfs-winfsp-host.exe (WinFSP host)
#   - Voice runtime: Whisper GGML model + Piper TTS runtime/voice (see below)
#
# Prerequisites:
#   - Build CLI binaries: just build-cli-windows-x64 (or build-cli-windows-arm64)
#   - Provision voice models: just provision-voice-models-windows

# Download/validate the voice runtime assets bundled into the Windows package.
# electron-builder packages resources/voice-models/** into the installer's
# resources/voice-models/ directory (see electron-app/electron-builder.yml
# win.extraResources). The `windows-package` profile pulls the Whisper base
# model + the Piper Windows runtime + the Piper Lessac voice model.
provision-voice-models-windows:
    @echo "Provisioning bundled voice models for the Windows package..."
    python3 "{{root-dir}}/scripts/provision-voice-local-models.py" --profile windows-package

# electron-builder 26 takes signtool from a variable that
# scripts/electron-builder-windows-toolsets.sh sets from the realized
# electron-builder-win-code-sign package of repro.nim (see the script).

# Build Electron app for Windows x64 (the MSI)
build-electron-windows-x64: electron-build-webui stage-ah-lib-runtime build-cli-windows-x64 provision-voice-models-windows
    @echo "Building Electron app for Windows x64..."
    cd electron-app && yarn build:dev
    cd electron-app && AH_MSI_GUARD_DLL="{{root-dir}}/target/x86_64-pc-windows-msvc/release/ah_msi_guard.dll" bash "{{root-dir}}/scripts/electron-builder-windows-toolsets.sh" yarn electron-builder --publish never --win --x64
    @echo "Windows packages built in electron-app/release/"

# Build Electron app for Windows arm64 (the MSI)
build-electron-windows-arm64: electron-build-webui stage-ah-lib-runtime build-cli-windows-arm64 provision-voice-models-windows
    @echo "Building Electron app for Windows arm64..."
    cd electron-app && yarn build:dev
    cd electron-app && AH_MSI_GUARD_DLL="{{root-dir}}/target/aarch64-pc-windows-msvc/release/ah_msi_guard.dll" bash "{{root-dir}}/scripts/electron-builder-windows-toolsets.sh" yarn electron-builder --publish never --win --arm64
    @echo "Windows arm64 packages built in electron-app/release/"

# Build Electron MSI installer only for Windows x64
build-electron-windows-msi: electron-build-webui stage-ah-lib-runtime build-cli-windows-x64 provision-voice-models-windows
    @echo "Building Electron MSI installer for Windows x64..."
    cd electron-app && yarn build:dev
    cd electron-app && AH_MSI_GUARD_DLL="{{root-dir}}/target/x86_64-pc-windows-msvc/release/ah_msi_guard.dll" bash "{{root-dir}}/scripts/electron-builder-windows-toolsets.sh" yarn electron-builder --publish never --win msi --x64
    @echo "MSI installer built in electron-app/release/"

# Build Electron MSI installer only for Windows arm64
build-electron-windows-msi-arm64: electron-build-webui stage-ah-lib-runtime build-cli-windows-arm64 provision-voice-models-windows
    @echo "Building Electron MSI installer for Windows arm64..."
    cd electron-app && yarn build:dev
    cd electron-app && AH_MSI_GUARD_DLL="{{root-dir}}/target/aarch64-pc-windows-msvc/release/ah_msi_guard.dll" bash "{{root-dir}}/scripts/electron-builder-windows-toolsets.sh" yarn electron-builder --publish never --win msi --arm64
    @echo "MSI installer built in electron-app/release/"

# Build portable sandbox-tools for macOS Electron bundle.
# Produces self-contained sandbox-tools binaries with no /nix/store references,
# suitable for embedding in the .app bundle at Contents/Resources/sandbox-tools/.
# Output: nix-out/sandbox-tools/{bin,lib}/
build-sandbox-tools-darwin:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-sandbox-tools-darwin requires macOS"; \
        exit 1; \
    fi
    @echo "Building portable sandbox-tools for macOS..."
    @mkdir -p nix-out/sandbox-tools
    @source "{{root-dir}}/scripts/lib/nix-gc-roots.sh"; \
        ah_nix_gc_roots_begin; \
        SANDBOX_TOOLS_PATH=$(ah_nix_build_rooted sandbox-tools-portable .#sandbox-tools-portable); \
        echo "Copying sandbox-tools from $SANDBOX_TOOLS_PATH..."; \
        chmod -R u+w nix-out/sandbox-tools 2>/dev/null || true; \
        rm -rf nix-out/sandbox-tools/*; \
        cp -r "$SANDBOX_TOOLS_PATH/bin" nix-out/sandbox-tools/; \
        if [ -d "$SANDBOX_TOOLS_PATH/lib" ]; then \
            cp -r "$SANDBOX_TOOLS_PATH/lib" nix-out/sandbox-tools/; \
        else \
            mkdir -p nix-out/sandbox-tools/lib; \
        fi
    @echo "Portable sandbox-tools ready in nix-out/sandbox-tools/"

# Build the portable ONNX Runtime dylib closure for the macOS app bundle.
# `ah` links ONNX Runtime dynamically (fastembed -> ah-semantic-index, plus the
# voice neural-vad-onnx feature) as @rpath/libonnxruntime.<ver>.dylib. The Nix
# onnxruntime dylib drags an ~83-dylib /nix/store closure (protobuf + abseil), so
# a machine without Nix aborts at load. This stages a relocatable copy of that
# whole closure (all install names @loader_path-relative) into nix-out/onnxruntime/lib,
# which electron-builder embeds at Contents/Resources/cli/lib and afterPack.cjs
# signs. See specs/Packaging.md §Voice / §Binary Portability Requirements.
build-onnxruntime-portable-darwin:
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-onnxruntime-portable-darwin requires macOS"; \
        exit 1; \
    fi
    @echo "Building portable ONNX Runtime dylib closure for macOS..."
    @mkdir -p nix-out/onnxruntime
    @source "{{root-dir}}/scripts/lib/nix-gc-roots.sh"; \
        ah_nix_gc_roots_begin; \
        ORT_PORTABLE_PATH=$(ah_nix_build_rooted onnxruntime-portable .#onnxruntime-portable); \
        echo "Copying onnxruntime closure from $ORT_PORTABLE_PATH..."; \
        chmod -R u+w nix-out/onnxruntime 2>/dev/null || true; \
        rm -rf nix-out/onnxruntime/*; \
        cp -r "$ORT_PORTABLE_PATH/lib" nix-out/onnxruntime/; \
        chmod -R u+w nix-out/onnxruntime/lib
    @echo "Portable onnxruntime ready in nix-out/onnxruntime/lib ($(ls -1 nix-out/onnxruntime/lib | wc -l | tr -d ' ') dylibs)"

# ============================================================================
# Electron macOS Desktop Application
# ============================================================================
# Build Electron-based desktop application for macOS.
# Produces DMG and PKG installers with universal binary support.
#
# The Electron app bundles:
#   - The ah CLI binary (for spawning `ah webui` subprocess)
#   - AI coding agent binaries (codex, codex-acp, claude-code-acp)
#   - Portable sandbox-tools (non-SIP GNU binaries for interpose shims)
#   - The AgentHarborFSKitExtension.appex (FSKit extension for AgentHarborFS)
#
# Prerequisites:
#   - Build CLI binaries:      just build-cli-darwin-universal
#   - Build AI agents:         just build-ai-agents-darwin
#   - Build sandbox tools:     just build-sandbox-tools-darwin
#   - Build FSKit extension:   just build-agentharborfs-extension-release

# Build Electron app for macOS (arch-specific — DMG and PKG)
# Builds for the current machine's architecture (arm64 or x64).
# For cross-arch builds, use the arch-specific targets or pass --arm64/--x64
# to electron-builder directly via build-electron-macos-skip-cli.
check-macos-codesign:
    ./scripts/check-macos-codesign.sh

build-electron-macos: check-macos-codesign electron-build-webui stage-ah-lib-runtime build-cli-darwin-current-arch build-ai-agents-darwin build-sandbox-tools-darwin build-onnxruntime-portable-darwin
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-electron-macos requires macOS"; \
        exit 1; \
    fi
    @echo "Building FSKit extension..."
    just build-agentharborfs-extension-universal
    @echo "Building Electron app for macOS..."
    cd electron-app && yarn build:dev
    cd electron-app && yarn electron-builder --mac
    @echo "macOS packages built in electron-app/release/"

# Build Electron DMG only for macOS (current architecture)
build-electron-macos-dmg: check-macos-codesign electron-build-webui stage-ah-lib-runtime build-cli-darwin-current-arch build-ai-agents-darwin build-sandbox-tools-darwin build-onnxruntime-portable-darwin
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-electron-macos-dmg requires macOS"; \
        exit 1; \
    fi
    @echo "Building FSKit extension..."
    just build-agentharborfs-extension-universal
    @echo "Building Electron DMG for macOS..."
    cd electron-app && yarn build:dev
    cd electron-app && yarn electron-builder --mac dmg
    @echo "DMG built in electron-app/release/"

# Build Electron PKG only for macOS (current architecture)
build-electron-macos-pkg: check-macos-codesign electron-build-webui stage-ah-lib-runtime build-cli-darwin-current-arch build-ai-agents-darwin build-sandbox-tools-darwin build-onnxruntime-portable-darwin
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-electron-macos-pkg requires macOS"; \
        exit 1; \
    fi
    @echo "Building FSKit extension..."
    just build-agentharborfs-extension-universal
    @echo "Building Electron PKG for macOS..."
    cd electron-app && yarn build:dev
    cd electron-app && yarn electron-builder --mac pkg
    @echo "PKG built in electron-app/release/"

# Build Electron for macOS without building CLI or AI agent binaries
# Use this if you've already built all binaries separately
build-electron-macos-skip-cli: check-macos-codesign electron-build-webui stage-ah-lib-runtime
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: build-electron-macos-skip-cli requires macOS"; \
        exit 1; \
    fi
    @ARCH="$(uname -m)"; \
    if [ "$ARCH" = "arm64" ]; then TRIPLE="aarch64-apple-darwin"; \
    else TRIPLE="x86_64-apple-darwin"; fi; \
    echo "Checking for pre-built CLI binaries ($TRIPLE)..."; \
    test -f "target/$TRIPLE/release/ah" || (echo "Missing: target/$TRIPLE/release/ah" && exit 1); \
    echo "Checking for AI agent binaries ($TRIPLE)..."; \
    test -f "target/$TRIPLE/release/codex" || (echo "Missing: AI agent binaries - run 'just build-ai-agents-darwin'" && exit 1)
    @echo "Checking for sandbox-tools..."
    @test -d nix-out/sandbox-tools/bin || (echo "Missing: nix-out/sandbox-tools/bin - run 'just build-sandbox-tools-darwin'" && exit 1)
    @echo "Checking for portable onnxruntime closure..."
    @test -f nix-out/onnxruntime/lib/libonnxruntime.1.24.4.dylib || (echo "Missing: nix-out/onnxruntime/lib - run 'just build-onnxruntime-portable-darwin'" && exit 1)
    @echo "Checking for FSKit extension..."
    @test -d adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension.appex || (echo "Missing: AgentHarborFSKitExtension.appex - run 'just build-agentharborfs-extension-release'" && exit 1)
    @echo "Building Electron app for macOS..."
    cd electron-app && yarn build:dev
    cd electron-app && yarn electron-builder --mac
    @echo "macOS packages built in electron-app/release/"

# Verify Electron macOS packages
verify-electron-macos path="":
    @if [ "$(uname -s)" != "Darwin" ]; then \
        echo "Error: verify-electron-macos requires macOS"; \
        exit 1; \
    fi
    @echo "Verifying Electron macOS package..."
    @if [ -n "{{path}}" ]; then \
        ./scripts/verify-macos-signing.sh "{{path}}"; \
    else \
        echo "Looking for package in electron-app/release/..."; \
        find electron-app/release -name "*.dmg" -o -name "*.pkg" | head -1 | xargs -I{} ./scripts/verify-macos-signing.sh {}; \
    fi

# =============================================================================
# Version Management
# =============================================================================
#
# Commands for managing the Agent Harbor version across all components.
# See specs/Versioning-Strategy.md for the full versioning strategy.
#
# Version is maintained in:
#   - Cargo.toml (workspace.package.version) - primary source of truth
#   - package.json files (electron-app, webui, js-libs, etc.)
#   - Info.plist files (macOS app and extensions)
#   - BOTH Cargo.lock files (root and platform/), which pin the workspace
#     version through cross-workspace path dependencies. The bump- recipes
#     refresh them via `just refresh-cargo-locks`; see that recipe's comment
#     for why refreshing only the root lock breaks `just check-cargo-lock`.
#
# Workflow:
#   1. Bump version: just bump-patch  (or bump-minor, bump-major)
#   2. Review:       git diff && git -C platform diff
#   3. Commit the refreshed submodule lock, then bump the gitlink:
#                    git -C platform commit -m "chore(release): refresh Cargo.lock" Cargo.lock
#   4. Commit:       git add -A && git commit -m "chore(release): Bump version to X.Y.Z"
#   5. Tag:          just create-version-tag
#   6. Push:         git push && git push --tags

# Show current version
show-version:
    @./scripts/bump-version.sh --show

# Bump patch version (0.1.0 -> 0.1.1)
# Use for: bug fixes, security patches, documentation updates
bump-patch:
    ./scripts/bump-version.sh patch

# Bump minor version (0.1.0 -> 0.2.0)
# Use for: new features, backward-compatible enhancements
bump-minor:
    ./scripts/bump-version.sh minor

# Bump major version (0.1.0 -> 1.0.0)
# Use for: breaking changes, major API redesigns
bump-major:
    ./scripts/bump-version.sh major

# Set version to a specific value
# Usage: just set-version 2.0.0
set-version version:
    ./scripts/bump-version.sh --set "{{version}}"

# Create a git tag for the current version and push it
# This triggers the release workflow in CI
create-version-tag:
    ./scripts/create-version-tag.sh

# ── AH base-image versions ────────────────────────────────────────────────
#
# Mirrors the AH-version bump-* / create-version-tag targets above, but
# per-image, since each ghcr.io/agent-harbor/<image> tracks its own
# semver. State lives in images/versions.json; bump + tag trigger the
# `.github/workflows/build-and-push-ah-base-images.yml` pipeline on a
# tag-push matching `images/<image>/v<semver>`.
#
# Typical release flow for an image:
#   just show-image-version macos-tahoe        # peek current version
#   just bump-image-patch macos-tahoe          # bump in images/versions.json
#   git diff                                   # review
#   git add images/versions.json && git commit -m "chore(images): bump macos-tahoe to 0.1.1"
#   just create-image-tag macos-tahoe          # creates images/macos-tahoe/v0.1.1
#   git push && git push --tags                # workflow fires, builds + pushes to GHCR

# List every tracked image and its current version
list-image-versions:
    @./scripts/bump-image-version.sh --list

# Show the current version of one image (e.g. `just show-image-version macos-tahoe`)
show-image-version image:
    @./scripts/bump-image-version.sh --show {{image}}

# Bump patch version for one image (0.1.0 -> 0.1.1)
# Use for: re-publish a base image with non-semantic changes (cachix
# re-spin, package upgrade pass, drift catch-up)
bump-image-patch image:
    ./scripts/bump-image-version.sh patch {{image}}

# Bump minor version for one image (0.1.0 -> 0.2.0)
# Use for: new pre-installed tools, opt-in features, backward-compatible
# changes to the base-image surface
bump-image-minor image:
    ./scripts/bump-image-version.sh minor {{image}}

# Bump major version for one image (0.1.0 -> 1.0.0)
# Use for: changes that downstream consumers must reconcile — kernel
# version jump, distro upgrade, base OS swap, breaking layout changes
bump-image-major image:
    ./scripts/bump-image-version.sh major {{image}}

# Set image version to a specific value
# Usage: just set-image-version macos-tahoe 0.5.0
set-image-version image version:
    ./scripts/bump-image-version.sh --set {{image}} {{version}}

# Create a git tag for one image's current version (triggers the
# build-and-push-ah-base-images workflow on push).
# Usage: just create-image-tag macos-tahoe
create-image-tag image:
    ./scripts/create-image-tag.sh {{image}}

# ── Operator-side escape hatch for base-image publish ─────────────────────
#
# The normal release path is the tag-push flow above (bump-image-* →
# create-image-tag → push --tags), which fires the
# .github/workflows/build-and-push-ah-base-images.yml workflow on
# macos-ci-runner-002 via the agent-harbor-ci-token-provider App.
#
# The targets below are for the cases where the workflow can't or
# shouldn't run — emergency overwrite of a clobbered tag, post-incident
# republish, validation on a developer Mac, etc. Both share code with
# the workflow via scripts/publish-base-image.sh +
# scripts/mint-app-installation-token.sh (same scripts, same logic;
# only the token-mint path differs — CI uses
# actions/create-github-app-token@v2, the escape hatch reads the PEM
# directly).
#
# Both targets take a PEM file as the last argument. The encrypted PEM
# lives in agent-harbor/infra; decrypt it with
# `(cd ../infra && just decrypt-secret machines/server/agent-harbor-prod-001/secrets/github-runners/agent-harbor-app-key.age) > /tmp/ah-pem && chmod 0600 /tmp/ah-pem`
# (assuming a sibling checkout layout), then pass /tmp/ah-pem here.

# Mint a 1-hour installation token from the App PEM and print to stdout.
# Usage: just mint-app-installation-token /tmp/ah-pem
mint-app-installation-token pem-file:
    @./scripts/mint-app-installation-token.sh {{pem-file}}

# Emergency: publish a locally-built Tart image to ghcr.io/agent-harbor/<image>.
# Mints a fresh App token from the PEM, logs Tart in, pushes, logs out
# (cleanup is in the script's EXIT trap).
#
# Usage:
#   just publish-base-image ah-macos-tahoe ghcr.io/agent-harbor/macos-tahoe:emergency /tmp/ah-pem
publish-base-image local-image remote-ref pem-file:
    #!/usr/bin/env bash
    set -euo pipefail
    token="$(./scripts/mint-app-installation-token.sh {{pem-file}})"
    printf '%s' "$token" | \
      ./scripts/publish-base-image.sh \
        {{local-image}} {{remote-ref}} --token-stdin

# Build all local documentation docsets
build-local-docs *args:
    scripts/local-docs/build-all-docsets {{args}}

# Verify docset installation for Zeal
install-local-docs:
    scripts/local-docs/install-to-zeal

# Incremental update of local docsets (rebuild all)
update-local-docs *args:
    scripts/local-docs/build-all-docsets {{args}}

# Query local docsets
query-docs pattern:
    scripts/local-docs/query-docsets "{{pattern}}"

# Smoke test: verify Nix-pinned computer-use runtimes (Node, Appium, FFmpeg, etc.)
computer-use-smoke:
    tests/computer-use/smoke_flake_builds_pinned_runtimes.sh

# Smoke test: verify computer-use fixture apps exist and golden contracts are well-formed
computer-use-fixtures-smoke:
    tests/computer-use/smoke_all_fixture_apps_build_and_match_golden_contracts.sh

# Build the WPF computer-use fixture (Windows only).
#
# `dotnet` comes from the Reprobuild dev environment that `windows-shell`
# activates, which is why this recipe is one line: the toolchain is declared in
# `repro.nim` (`dotnet-sdk >=10`), not installed by this recipe.
computer-use-wpf-fixture-build:
    scripts/build-computer-use-wpf-fixture.sh

# Smoke test: verify the Appium Mac2 driver is Nix-pinned and loads without network access
computer-use-macos-appium-mac2:
    tests/computer-use/smoke_macos_appium_mac2_driver_is_pinned_and_launches_offline.sh

# Smoke test (SEC-828, runs on Linux): the WebDriverAgentMac Origin/Host patch applies to the pinned Mac2 driver sources
computer-use-mac2-wda-sec828-patch:
    tests/computer-use/smoke_mac2_wda_sec828_patch_applies_to_pinned_sources.sh

# Smoke test: verify Xcode tooling works in the dev shell while cargo keeps the Nix-pinned SDK
computer-use-macos-xcode-toolchain:
    tests/computer-use/smoke_macos_xcode_toolchain_and_nix_sdk_coexist.sh

# Smoke test (M0.c Stage A): verify the private SkyLight session symbols still resolve, read-only
computer-use-macos-skylight-session-probe:
    tests/computer-use/smoke_macos_skylight_session_symbols_resolve.sh

# E2E (M0.d): check the managed macOS executor image definition, and — when a
# provisioned image is reachable (AH_MACOS_EXECUTOR_VM=<tart vm>) — run the real
# `ah desktop doctor --json` inside it and assert the permissions pre-granted to
# the signed Agent Harbor bundle identity. Build an image to run against with
# nix/vm-recipes/macos-executor/build-macos-executor-image.sh.
computer-use-macos-managed-executor-image:
    tests/computer-use/e2e_macos_managed_substrate_reports_pregranted_permissions.sh

# E2E (M0.d): the unattended driver behind the Computer-Use macOS executor
# workflow. Builds a FRESH guest from the pinned base, reboots it exactly once
# (console auto-login lands on the next boot; a second boot breaks the
# accessibility tree), exports AH_MACOS_EXECUTOR_VM, runs the live macOS
# computer-use suites against it, and deletes the guest even on failure or
# cancellation. Every suite's pass count and skip allowance is checked, so a
# suite that quietly falls back to its definition half fails instead of going
# green. Needs an Apple-Silicon macOS host with tart — it CANNOT run on a
# GitHub-hosted macOS runner (no nested virtualization). Pass --from-published
# to select the published artifact instead of provisioning one.
computer-use-macos-executor-ci *args:
    nix/vm-recipes/macos-executor/ci-macos-executor-suites.sh {{ args }}

# E2E (M0.c Stage B): the full session-viability matrix — gui/<uid>, a heartbeat
# LaunchAgent, NSAccessibility reachability of the fixture app, screen capture,
# and session persistence — measured against a provisioned macOS executor image
# (AH_MACOS_EXECUTOR_VM=<tart vm>). The live half REBOOTS the guest and rewrites
# its auto-login configuration, so point it only at a disposable image.
computer-use-macos-stage-b-session-viability:
    tests/computer-use/e2e_macos_stage_b_session_viability.sh

# E2E (M3.c): macOS isolated-session routing — the CLI and the MCP server must
# agree on the tree read from the managed image's long-lived `agent-harbor` Aqua
# session, the operator's control session must be provably unperturbed, and the
# RustDesk roundtrip's packaging blocker must still be the blocker it claims.
# The source halves run everywhere, including Linux CI; the live halves run
# against a provisioned image (AH_MACOS_EXECUTOR_VM=<tart vm>) and stage a
# fixture app into the guest, so point them only at a disposable image.
computer-use-macos-isolated-session: computer-use-macos-isolated-session-contract computer-use-macos-isolated-session-control computer-use-macos-isolated-session-rustdesk

# E2E (M3.c): the CLI and the MCP server must return identical normalized trees
# for the fixture running in the isolated session.
computer-use-macos-isolated-session-contract:
    tests/computer-use/e2e_macos_isolated_session_cli_and_mcp_contract_match.sh

# E2E (M3.c): automation in the agent session must leave the operator's control
# session — frontmost application and clipboard — untouched.
computer-use-macos-isolated-session-control:
    tests/computer-use/e2e_macos_primary_control_session_is_not_perturbed.sh

# E2E (M3.c): the RustDesk click roundtrip's packaging blocker, asserted at the
# source so it fails the day it stops being a blocker.
computer-use-macos-isolated-session-rustdesk:
    tests/computer-use/e2e_macos_managed_agent_session_rustdesk_click_roundtrip.sh

# E2E (M3.c): `ah desktop windows` and `ah desktop list-apps` on the isolated
# route, through *both* public entry points. The source half runs everywhere,
# including Linux CI: each verb's route must dispatch into `gui/<uid>` rather
# than read in the caller's context, the CLI verb and the MCP tool must go
# through the same `provider` call, both verbs must be declared, mapped and
# executed by the MCP server with every filter the CLI takes, the arm that
# names the still-unexecuted verbs must still refuse rather than answer with an
# empty success, the dispatched argv must ask for JSON and carry its filters,
# and the boundary must re-parse through the macOS listing types — which, being
# macOS-local, are strict about added fields in a way the shared M1.c manifest
# cannot be. The live half runs against a provisioned image
# (AH_MACOS_EXECUTOR_VM=<tart vm>) and runs *both routes for both verbs*: the
# fixture must be visible on the isolated route and absent from the SSH-context
# one. That control is what makes the result non-vacuous — `list-apps` in an
# SSH child succeeds and returns a well-formed listing of the wrong session,
# with no error anywhere. It then reads each listing through the MCP server too
# and requires the payloads to be identical, bracketing each MCP read between
# two CLI reads that must agree — a live desktop makes that equality true only
# of a moment, and the bracket is what shows the moment held. It stages a
# fixture app into the guest, so point it only at a disposable image.
computer-use-macos-isolated-listings:
    tests/computer-use/e2e_macos_isolated_window_and_app_listing.sh

# E2E (M3.d): macOS isolated screenshot and recording — a screenshot and a
# three-second recording captured inside the managed image's `agent-harbor` Aqua
# session through `screencapture(1)`, described by the M1.c artifact manifest,
# and re-decoded on the host to check the manifest was telling the truth. The
# source half runs everywhere, including Linux CI, and also asserts the four
# clauses of the RustDesk blocker so the day any of them lifts this test fails
# rather than staying blocked by inertia. The live half runs against a
# provisioned image (AH_MACOS_EXECUTOR_VM=<tart vm>), stages the AppKit fixture
# into it and launches it with `--animate`, so point it only at a disposable
# image — never at a workstation.
computer-use-macos-isolated-screenshot-recording:
    tests/computer-use/e2e_macos_isolated_screenshot_recording_and_remote_click.sh

# E2E (M3.b1): the macOS custom speech synthesis provider — an
# AVSpeechSynthesisProviderAudioUnit app extension built with the Command Line
# Tools alone, registered under com.apple.AudioUnit-Speech, published as a
# system voice, and driven by VoiceOver reading the AppKit accessibility
# fixture. The source half runs everywhere, including Linux CI; the live half
# runs against a provisioned image (AH_MACOS_EXECUTOR_VM=<tart vm>), installs
# an app bundle into the guest's /Applications and turns VoiceOver on inside
# it, so point it only at a disposable image — never at a workstation.
computer-use-macos-speech-provider:
    tests/computer-use/e2e_macos_speech_provider_captures_text_and_kind.sh

# E2E (M3.b2): the macOS notification fallback — an AXObserver on
# kAXAnnouncementRequestedNotification, which captures the announcements an
# application posts on purpose but never VoiceOver's own readout. It exists
# because the M3.b1 provider API is macos(13.0) while this one is macos(10.7);
# the only image this repository pins is 26.5, so the live half records that
# the fallback is NOT needed there and forces it anyway with
# --backend notification. The source half runs everywhere, including Linux CI;
# the live half runs against a provisioned image (AH_MACOS_EXECUTOR_VM=<tart
# vm>) and stages a fixture app into it, so point it only at a disposable
# image.
computer-use-macos-notification-fallback:
    tests/computer-use/e2e_macos_voiceover_notification_fallback_on_older_image.sh

# E2E (M3.b3): the macOS desktop_sr_* verbs and the unified speech-event
# schema. The source half runs everywhere, including Linux CI: it extracts the
# emitted field set from all four places that define it — the Linux
# speech-dispatcher module, the macOS provider, the macOS notification path and
# the shared Rust SpeechEvent — and requires them to agree, with a mutated copy
# of one tap as the comparator's own control. The live half drives a real
# VoiceOver on a provisioned image (AH_MACOS_EXECUTOR_VM=<tart vm>): it starts
# sr-assert-speech against an *empty* capture, confirms it is still blocked,
# and only then submits the AppKit fixture form through the desktop automation
# API — so the assertion can only pass on speech that arrived while it was
# already waiting. It installs an app bundle into the guest's /Applications and
# turns VoiceOver on inside it, so point it only at a disposable image — never
# at a workstation.
computer-use-macos-sr-tools:
    tests/computer-use/e2e_macos_voiceover_alert_assertion_after_submit.sh

# Validate the Linux computer-use prerequisite substrate (doctor + session bootstrap)
computer-use-linux-substrate:
    tests/computer-use/e2e_linux_doctor_reports_capabilities.sh
    tests/computer-use/e2e_linux_zero_touch_session_bootstrap.sh
    tests/computer-use/e2e_linux_click_scroll_drag_roundtrip.sh

# Exercise real pointer and semantic input in an AH-managed headless Sway session
computer-use-linux-pointer:
    tests/computer-use/e2e_linux_click_scroll_drag_roundtrip.sh

# GuiAssert GS15 e2e_ah_computer_use_suite_on_guiassert_backend (GA5a): the Linux
# computer-use suite (tests/computer-use/e2e_linux_*) on the default substrate,
# GuiAssert on Linux, in private linux-sway and linux-xvfb GuiAssert sessions.
# Arguments go to the script (--sessions, --only, --substrate native for the
# native opt-out).
[positional-arguments]
computer-use-guiassert-linux *args:
    tests/computer-use/run_linux_computer_use_suite.sh "$@"

# Arguments go to the script (--sessions, --with-native, --evidence).
# GuiAssert GS13 consumer leg: Linux computer-use scenarios on the GuiAssert substrate
[positional-arguments]
computer-use-guiassert-parity-linux *args:
    tests/computer-use/parity_linux_guiassert_substrate.sh "$@"

# Run the unified E2E test
[positional-arguments]
test-unified-e2e *args:
    AH_UNIFIED_E2E=1 scripts/run-test-suite.sh cargo nextest run -p unified-e2e "$@"

# Run the mock-LLM-driven voice dialogue E2E against provisioned local models.
[positional-arguments]
test-unified-voice-audio *args:
    python3 "{{root-dir}}/scripts/provision-voice-local-models.py" --profile real-loop
    AH_UNIFIED_E2E=1 "{{root-dir}}/scripts/run-test-suite.sh" bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} cargo nextest run -p unified-e2e --features local-voice-models --test voice_audio_channels --profile single'"$({{quote-args}})"

# Run the Complete REST focused E2E harness suite
[positional-arguments]
test-complete-rest-e2e *args:
    AH_UNIFIED_E2E=1 scripts/run-test-suite.sh cargo nextest run -p unified-e2e --test complete_rest_harness "$@"

# Make sure the persistent AgentHarborFS-FUSE test mount the bench harness
# expects (`~/.cache/agent-harbor/fuse_mount`) is mounted via the daemon.
# The bench's `_find_fuse_mount` falls back to that path when the daemon's
# default mount point doesn't have a `.agentharborfs/control` shim, so without
# this step the `ah-agentharborfs-fuse` config can't probe the FUSE host and
# fails with EACCES on the workspace's chdir.  Idempotent: a no-op if
# the mount is already healthy at that path.
bench-ah-mount-fuse:
    bash scripts/bench-mount-fuse.sh

# Print the daemon-socket env-var incantation the bench needs.  The bench
# binary resolves the daemon socket from its CWD's git worktree, which
# from inside a bench-managed clone (e.g. `resources/bench-repos/agent-harbor-full/`)
# resolves to a worktree-suffixed path no daemon is bound to.  Pinning
# `AH_FS_SNAPSHOTS_DAEMON_SOCKET` makes every \`ah\` invocation talk to
# the one daemon you actually have running.
bench-ah-env:
    @echo 'Run the bench with this prefix to reach the running daemon:'
    @echo '  AH_DEV_MODE= AH_FS_SNAPSHOTS_DAEMON_SOCKET=/run/user/$$(id -u)/agentharborfsd/ah-fs-snapshots-daemon \'
    @echo '    just bench-ah-ci [args]'

# Run CI-tier benchmarks (~2 min): lua, synthetic-read, synthetic-write
bench-ah-ci *args:
    python3 bench/ah_bench.py --tier ci --mode sandbox {{args}}

# Build the exact release binaries consumed by the benchmark workflow. AgentHarborFS
# and Git support are unconditional; ZFS and Btrfs come from ah-cli's default features.
ci-benchmark-build:
    cargo build --release -p ah-cli
    cargo build --release -p llm-api-proxy

# The hub hot-path harness in CI (HHP-M1, HPA-AREQ3): release binaries, the
# gate's tests, and the gated scaled-down run (bench/hub-hot-paths/ci.sh).
hub-hot-paths-build:
    # Two builds: `--bin ah` would filter ah-hub-loadgen's binary out too.
    cargo build --release -p ah-cli --bin ah
    cargo build --release -p ah-hub-loadgen

test-hub-hot-paths-gate:
    cd "{{root-dir}}" && python3 -I bench/hub-hot-paths/test_ci_gate.py

hub-hot-paths-ci *args:
    "{{root-dir}}/bench/hub-hot-paths/ci.sh" {{args}}

# Preserve the release-mode throughput contract while entering through the shared
# test resource guard used by every canonical test target.
test-benchmark-throughput-contracts:
    "{{root-dir}}/scripts/run-test-suite.sh" env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" cargo test --release -p ah-cli --lib cloud_coding::performance_tests -- --test-threads=1 --nocapture

# Parse workflow-dispatch inputs as data and run the fixed CI-tier benchmark.
ci-benchmark-run:
    "{{root-dir}}/scripts/run-ci-benchmarks.sh"

# Run report-tier benchmarks (~10 min): ci + httpie, flask
bench-ah-report *args:
    python3 bench/ah_bench.py --tier report --mode sandbox --html bench-results.html {{args}}

# Run full benchmarks (~60+ min): all projects including cpython, rustc
bench-ah-full *args:
    python3 bench/ah_bench.py --tier full --mode sandbox --html bench-results.html {{args}}

# Run a custom script across a test matrix on a project repo
# Example: just bench-ah-run my_script.sh --projects lua
# Example: just bench-ah-run my_script.sh --projects lua --sandbox yes --fs zfs,agentharborfs-fuse
# Example: just bench-ah-run my_script.sh --projects lua --sandbox no
bench-ah-run script *args:
    python3 bench/ah_bench.py --run-script {{script}} {{args}}

# Run benchmarks with custom options (pass any flags after --)
bench-ah *args:
    python3 bench/ah_bench.py {{args}}

# Self-hosting benchmark: build + test agent-harbor itself across configs.
# Verifies that AH's sandbox/AgentHarborFS doesn't introduce compatibility issues
# when running over the in-tree codebase. Tests two focused crates:
#   - ah-config-types  (75 tests, fast)
#   - agentharborfs-core --lib (178 tests, exercises filesystem code)
# Skips configs that need the privileged ah-fs-snapshots-daemon (zfs, btrfs,
# agentharborfs-interpose) — start that with `just start-ah-fs-snapshots-daemon`
# beforehand to include them via the wrapper bench-ah-self-host-all.
bench-ah-self-host *args:
    python3 bench/ah_bench.py \
      --projects agent-harbor-config,agent-harbor-agentharborfs-core \
      --configs in-place,vanilla,ah-in-place,ah-git,ah-agentharborfs-fuse \
      --runs 3 --warmup 1 \
      --html agent-harbor-bench-report.html \
      --output agent-harbor-bench.json \
      --detailed-output agent-harbor-bench-detailed.json \
      {{args}}

# Self-hosting benchmark including daemon-backed providers (zfs, btrfs,
# agentharborfs-interpose). Requires the ah-fs-snapshots-daemon to be running.
bench-ah-self-host-all *args:
    python3 bench/ah_bench.py \
      --projects agent-harbor-config,agent-harbor-agentharborfs-core \
      --runs 3 --warmup 1 \
      --html agent-harbor-bench-report.html \
      --output agent-harbor-bench.json \
      --detailed-output agent-harbor-bench-detailed.json \
      {{args}}

# Built-in compilation benchmarks: Nim bootstrap, LLVM subset, Chromium.
#
# Each recipe drives `python3 bench/ah_bench.py --run-script` over the
# canonical 3+1-way matrix from the spec:
#
#   • vanilla            — git worktree, no Agent Harbor at all
#   • sandbox-only       — AH sandbox, snapshots disabled (no FS overlay)
#   • sandbox-agentharborfs    — AH sandbox + AgentHarborFS kernel mount (FUSE on
#                          Linux/macOS, WinFsp on Windows -- the Windows
#                          transport that SHIPS); ×2 cells
#                          via --snapshot-modes:
#                          snap=none  — overlay active, but no per-phase
#                                       ah_snapshot calls
#                          snap=taken — same as above, plus an
#                                       `ah agent fs snapshot` after each
#                                       phase of the build script
#   • sandbox-agentharborfs-interpose — AH sandbox + the AgentHarborFS interpose
#                                 TRANSPORT (a measurement instrument, not a
#                                 product path -- see the note below)
#                                 (LD_PRELOAD on Linux, Detours DLL
#                                 injection on Windows via
#                                 agentharborfs-interpose-shim; same ×2 with
#                                 snapshot modes as the FUSE arm).
#
# Together these answer: (a) what does the AH sandbox cost over a clean
# worktree, (b) what does the FUSE-style AgentHarborFS cost on top of the bare
# sandbox, (c) what does the interpose-style AgentHarborFS cost, and (d) what
# does taking a per-phase snapshot cost on top of either AgentHarborFS mode.
#
# HOW TO READ (c): the two AgentHarborFS arms are NOT two product options
# being priced against each other.  On Windows the kernel-mount arm
# (agentharborfs-winfsp) is the transport that ships to end users and is the
# one whose cost matters commercially; the interpose arm is a MEASUREMENT
# INSTRUMENT -- the kernel serves file I/O on a forwarded handle, so it prices
# FsCore with no transport in the data path.  Its number is an input to
# "is the WinFsp arm's overhead adapter or core?", not a recommendation.
# It is also not a fallback for the other; see
# specs/Sandboxing/Local-Sandboxing-on-Windows.md section 1.1.
# Caveat for Windows interpose cells specifically: with the default
# per-process device map installed, everything the shim does not hook transits
# the WinFsp host, so sandbox-agentharborfs-interpose prices FsCore PLUS the
# transport and the instrument is not clean.  The cell that isolates FsCore is
# sandbox-agentharborfs-interpose-no-safety-net, which the Windows bench-nim
# axis includes: it drops the device map (and the mount it targets) so FD
# forwarding is alone in the path.  Its number is a MEASUREMENT only -- with
# no safety net a syscall that escapes the shim's hooks reaches the HOST
# workspace -- and the report carries that warning next to the cell.  Do not
# export AGENTHARBORFS_INTERPOSE_SAFETY_NET=0 by hand for this: a run-level
# export applies to every cell and the report cannot tell which posture
# produced which number.

# Print the per-provider availability matrix for the current host so you
# can see which cells `just bench-nim` can run, which are normal platform
# skips, and which missing runtime prerequisites will block the recipe.
# Useful for diagnosing a missing zfs/agentharborfs-winfsp/agentharborfs-fuse/
# agentharborfs-fskit cell on a fresh dev machine.
bench-providers:
    python3 bench/ah_bench.py --list-providers

# Run the benchmark harness regressions before committing harness changes.
test-bench-harness:
    python3 -m unittest discover -s bench -p 'test_*.py'

# Nim compiler bootstrap (Nim ≈ 5–15 min cold).
# Recreates upstream's build_all.sh: csources clone, csources build (stage0
# nim via gcc), koch compile, koch boot -d:release, koch tools.
bench-nim *args: test-bench-harness
    python3 bench/ah_bench.py \
      --projects nim-bootstrap \
      --run-script bench/scripts/builtin/bench-nim-bootstrap.sh \
      --sandbox both \
      --fs bench-nim \
      --snapshot-modes none,taken \
      --warmup-level none \
      --output bench-nim-bootstrap.json \
      --detailed-output bench-nim-bootstrap-detailed.json \
      --html bench-nim-bootstrap.html \
      {{args}}

# Subset of LLVM: clang front-end + X86 backend, Release with Ninja.
# Phases: cmake configure, build LLVMSupport, build llc, build clang.
# Expect 10–30 min cold on a modern multicore.
bench-llvm-subset *args:
    python3 bench/ah_bench.py \
      --projects llvm-subset \
      --run-script bench/scripts/builtin/bench-llvm-subset.sh \
      --sandbox both \
      --fs {{ BENCH_FS_PROVIDERS }} \
      --snapshot-modes none,taken \
      --warmup-level none \
      --output bench-llvm-subset.json \
      --detailed-output bench-llvm-subset-detailed.json \
      --html bench-llvm-subset.html \
      {{args}}

# Chromium: depot_tools bootstrap, gclient fetch --no-history, gn gen,
# autoninja of a single target (base_unittests by default). Expect
# 30–90 min cold on a modern multicore plus ~50 GB of disk per worktree.
# Override the target via AH_BENCH_CHROMIUM_TARGET=<gn-target>.
bench-chromium *args:
    python3 bench/ah_bench.py \
      --projects chromium-build \
      --run-script bench/scripts/builtin/bench-chromium.sh \
      --sandbox both \
      --fs {{ BENCH_FS_PROVIDERS }} \
      --snapshot-modes none,taken \
      --warmup-level none \
      --output bench-chromium.json \
      --detailed-output bench-chromium-detailed.json \
      --html bench-chromium.html \
      {{args}}

# Most-ambitious Chromium benchmark: build the shipping browser plus the
# install / automation / headless variants from one pristine source tree.
# Phases: depot_tools-bootstrap, fetch (--no-history), runhooks, gn-gen,
# then one build-<target> phase per target — currently:
#   build-chrome, build-content_shell, build-mini_installer, build-chromedriver.
# Expect 2–5 hours per cold cell on a fast multicore plus 80–150 GB of
# disk per worktree. Override the target list via
# AH_BENCH_CHROMIUM_TARGETS=<comma,separated,targets>. Use
# AH_BENCH_CHROMIUM_OUT_ARGS to retune gn args.
bench-chromium-multi *args:
    python3 bench/ah_bench.py \
      --projects chromium-multi-target \
      --run-script bench/scripts/builtin/bench-chromium.sh \
      --sandbox both \
      --fs {{ BENCH_FS_PROVIDERS }} \
      --snapshot-modes none,taken \
      --warmup-level none \
      --output bench-chromium-multi.json \
      --detailed-output bench-chromium-multi-detailed.json \
      --html bench-chromium-multi.html \
      {{args}}

# Run the full built-in benchmark suite sequentially. Each recipe writes
# its own JSON pair (bench-<name>.json + bench-<name>-detailed.json).
bench-builtin: bench-nim bench-llvm-subset bench-chromium

# Windows-only: rebase every msys-*.dll in Git Bash so its preferred
# ImageBase no longer overlaps WinFsp's kernel-side per-IRP allocations.
# Required once per Git Bash install (re-run after scoop/winget upgrades).
# MUST be invoked from a fresh cmd.exe with no bash sessions alive;
# the script will refuse otherwise. See
# specs/AgentHarborFS/Cygwin-Binary-Rebasing.md for the why.
# Only processes with this install's DLLs actually loaded are ever killed,
# and only after confirmation -- pass `/y` to confirm non-interactively
# (e.g. `just winfsp-rebaseall /y`).
[windows]
winfsp-rebaseall *args:
    cmd /c scripts\winfsp-rebaseall.bat {{args}}

# Windows-only: read the PE ImageBase of the active msys-2.0.dll and
# report whether it has been moved out of the Cygwin factory range.
# Cheap, non-destructive, safe to run from inside bash.
[windows]
winfsp-rebase-check:
    bash scripts/winfsp-rebase-check.sh

# Full self-host bench: compile the entire workspace and run all rust tests
# (`just test-rust`) under vanilla worktree vs. AgentHarborFS-FUSE. The daemon
# should be running with a backstore sized for the full target/ tree —
# typically the hostfs backstore (spills writes to disk):
#
#     AGENTHARBORFS_FUSE_BACKSTORE=hostfs just clean-restart-ah-fs-snapshots-daemon
#
# Expect 30–60 minutes per cold run.
bench-ah-self-host-full *args:
    python3 bench/ah_bench.py \
      --projects agent-harbor-full \
      --configs vanilla,ah-agentharborfs-fuse \
      --runs 1 --warmup 0 \
      --html agent-harbor-full-bench-report.html \
      --output agent-harbor-full-bench.json \
      --detailed-output agent-harbor-full-bench-detailed.json \
      {{args}}

# Free disk space by cleaning build artifacts.
# This is the nuclear option: `cargo clean` deletes THIS checkout's entire
# target directory and costs a full rebuild. Reach for the two sweeps first —
# they reclaim the accumulated caches without discarding the artifacts you are
# about to need. `sweep-cargo-target` prunes stale incremental sessions;
# `sweep-cargo-deps` evicts dep artifacts no build has read in a fortnight,
# which is where the bulk of the space actually is.
free-disk-space:
    cargo clean

# Reclaim disk space in the relocated Cargo target root.
#
# The dev shell moves Cargo's output to
# `${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace-id>`, which
# `just clean` (git clean, inside the worktree) cannot see and `cargo clean`
# only ever prunes one checkout's worth of. Left alone it grows until the host
# hits ENOSPC, and ENOSPC does not present as a disk error — it presents as a
# truncated object file or an opaque linker failure. Run this instead of
# improvising `rm -rf`.
#
# Defaults are safe to run while other builds are in flight: only finalized
# incremental sessions older than 24h are pruned. `--dry-run` reports first;
# `--orphans` additionally removes target dirs belonging to checkouts that no
# longer exist. See scripts/sweep-cargo-target.sh --help.
[doc('Reclaim disk space in the relocated Cargo target root (see --help)')]
sweep-cargo-target *args:
    "{{root-dir}}/scripts/sweep-cargo-target.sh" {{args}}

# Keep the shared Cargo target root under its size cap and /home above its
# free-space floor by evicting whole per-workspace target dirs, least recently
# built first. Never touches a dir a live process holds (cwd, exe, fd, mmap,
# argv, CARGO_TARGET_DIR, or a flock on `.cargo-lock`), a dir whose checkout is
# in use (a process in it, or a git change within 72h), or this shell's own.
# The dev shell already runs it detached on entry, at most hourly; this recipe
# runs it in the foreground. Start with `--dry-run`, which writes nothing.
# Defaults: cap 40% of the volume; floor 5% of the volume up to 100 GiB, at
# least the disk guard's + 10 GiB; minimum idle 6h above the floor, 1h below. See scripts/sweep-cargo-target-lru.sh --help and
# docs/contributors/Cargo-Target-Disk-Policy.md § 6.
[doc('Evict least-recently-built whole target dirs to keep the cargo-target root under its cap (see --help)')]
sweep-cargo-target-lru *args:
    "{{root-dir}}/scripts/sweep-cargo-target-lru.sh" {{args}}

# Keep ONE target dir (this shell's $CARGO_TARGET_DIR by default) within a
# per-profile cap by pruning whole Cargo units, least recently used first.
# Never prunes a unit used within the hour, a unit of a suite that is still
# running, or one with a file a live process holds; a running cargo (held
# `.cargo-lock`) defers the profile. scripts/run-test-suite.sh already runs it
# before and after every suite, and the dev shell hourly; this recipe runs it
# in the foreground. Start with `--dry-run`. Default cap 120G per profile. See
# scripts/prune-cargo-target-units.sh --help and
# docs/contributors/Cargo-Target-Disk-Policy.md § 7.
[doc('Prune least-recently-used Cargo units inside one target dir to keep each profile under its cap (see --help)')]
prune-cargo-target-units *args:
    "{{root-dir}}/scripts/prune-cargo-target-units.sh" {{args}}

# The scheduled entry point for the whole cargo-target root (#692): evict every
# target dir nobody has built in 3 days (--max-idle-days), then prune every
# Cargo unit nobody has used in 3 days (--max-unused-days) inside the dirs that
# remain, and print what went and how much it freed. Held dirs and units, a
# running suite's units and anything used within the hour stay. Linux reads
# holders from /proc, macOS from lsof and ps. A timer runs the same script
# through the flake package: `nix build .#cargo-target-prune` and
# `ah-cargo-target-prune`. Start with `--dry-run`, which writes nothing. See
# scripts/prune-cargo-target-root.sh --help and
# docs/contributors/Cargo-Target-Disk-Policy.md § 8.
[doc('Scheduled cleanup of the cargo-target root: evict dirs idle 3 days, prune units unused 3 days (see --help)')]
prune-cargo-target-root *args:
    "{{root-dir}}/scripts/prune-cargo-target-root.sh" {{args}}

# Evict stale `deps/` artifacts from the shared Cargo target root.
#
# The companion of `sweep-cargo-target`, not a replacement for it, and the two
# are separate because they prune disjoint things by incompatible rules. That
# recipe prunes `incremental/` by session age, which it can do safely because a
# finalized session's mtime really is its last-written time. `deps/` admits no
# such rule: a stable dependency's `.rlib` is old and live at the same time. So
# this recipe hands the job to cargo-sweep, which decides from Cargo's own
# fingerprints — it keeps every build unit whose `.fingerprint/` entry has been
# read inside the window and removes only hash-named files outside it, and it
# never looks at `incremental/` at all.
#
# This matters because `deps/` is where the space actually goes: 290 GiB of a
# measured 371 GiB root, accumulated because many worktrees share one target
# dir and nothing evicts the artifacts of checkouts that are gone.
#
# Reports only by default — `--apply` is required to delete, which is stricter
# than sweep-cargo-target's default because a discarded dep artifact costs a
# recompile rather than a cold incremental start. Don't `--apply` during a
# build. `--days=N` (default 14, chosen from measurements recorded in the
# script) or `--maxsize=SIZE`. See scripts/sweep-cargo-deps.sh --help.
[doc('Evict stale deps/ artifacts from the shared Cargo target root (see --help)')]
sweep-cargo-deps *args:
    "{{root-dir}}/scripts/sweep-cargo-deps.sh" {{args}}

# Report test binaries that have outlived the run that launched them.
#
# The third tool in the disk story, and the one that explains why a sweep can
# reclaim less than it reported: a stray test binary pins the `deps/` artifact
# it was exec'd from and can hold a `debug/incremental/*/s-*-working` session
# open, which makes `sweep-cargo-target` skip that crate's cache entirely. The
# target root is shared by every worktree, so one worktree's straggler is
# every worktree's straggler. Observed here: two fixture processes still
# running 1 day 22:58 after their run ended.
#
# Reports by default and never kills without `--kill`, because the cost of
# being wrong is asymmetric: a missed stray costs some disk until the next
# sweep, while a false positive destroys a test run that may have been going
# for over an hour. The verdict comes from the PARENT CHAIN, not from elapsed
# time — a binary supervised by a live `cargo-nextest` is never a candidate no
# matter how long it has been running. See
# docs/contributors/Cargo-Target-Disk-Policy.md and the script's own header.
#
# Exits 3 (not 1) when strays exist and were left alone, so a caller can tell
# "there are strays" from "this failed".
[doc('Report (or --kill) test binaries that outlived their run')]
reap-orphan-test-binaries *args:
    "{{root-dir}}/scripts/reap-orphan-test-binaries.sh" {{args}}

# Print per-profile cookie status for every Agent Browser Profile.
# Cross-reference the output against docs/contributors/Browser-Profile-Baseline.md
# to spot regressions. Known false negatives (Workspace Google + occasional
# ChatGPT first-login miss) are documented in that file. Once `ah browser doctor`
# (M2 of AH-Browser.milestones.org) lands, this recipe will be retired in favour of
# real DOM-marker canary checks.
check-browser-profiles:
    @echo "=== Agent Browser Profile Health ==="
    @ah browser-profiles list
    @echo
    @echo "=== Per-profile cookie status ==="
    @ah browser-profiles list | tail -n +2 | awk '{print $1}' | while read p; do \
        echo "--- $p ---"; \
        ah browser-profiles show "$p" 2>/dev/null | sed -n '/Service cookies/,/^$/p'; \
    done
    @echo "Cross-reference docs/contributors/Browser-Profile-Baseline.md for expected state."
