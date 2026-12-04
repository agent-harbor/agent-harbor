# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The ambient Agent Harbor variables a test run must not inherit.
#
# Source this file (`. scripts/lib/ambient-ah-vars.sh`) to get:
#
#   AH_INSTALLED_AH_VARS   array: an installed Agent Harbor's identity
#   AH_SESSION_AH_VARS     array: the session of an agent `ah` launched
#   ah_installed_vars_set  print the name of each installed variable set
#
# `scripts/run-test-suite.sh` unsets both lists before it starts a test.
# A test run that skips it (`AH_TEST_RESOURCE_GUARD=1 cargo nextest run …`)
# would keep them, so `scripts/check-test-resource-guard.sh` and
# `dev-bin/cargo` refuse such a run while an installed one is set.
#
# This is a denylist, not an allowlist: the suite's own knobs (`AH_TEST_*`,
# `AH_REQUIRE_*`, `AH_*_FIXTURE_BIN`, the workspace `AH_*_SIBLING` paths and
# what the wrapper exports) must still reach the tests. Tests that need any
# variable named here set it on the child they start.

# 1. An installed Agent Harbor (the home-manager and nix-darwin modules,
#    `nix/home-manager-module.nix` `home.sessionVariables`, and the wrapper in
#    `nix/lib/agent-harbor-wrapper.nix`) exports its own identity for every
#    login shell.
#    - `AH_BIN` is what `ah` reports as its own executable
#      (`ah_cli::daemon::identity_executable`), so a test's `ah` computed its
#      daemon payload identity for the INSTALLED binary, found the test's
#      daemon "of another build" and terminated it (on m3 that killed the test
#      process hosting the daemon in desktop_daemon_boundary).
#    - The e2e crates' `resolve_ah_bin` takes `AH_BIN` first, so a run that
#      keeps it tests the installed `ah` instead of this checkout's build
#      (`issues/2026-11-24-a-local-task-created-with-ah-priority-low-is-intermittently-stored-as-normal-on-linux.org`).
#    - The activation store, runtime root and GC-root variables likewise point
#      at the installed deployment, not at this checkout's `target/`.
AH_INSTALLED_AH_VARS=(
  AH_BIN AH_ACTIVATION_STORE AH_RUNTIME_ROOT AH_RUNTIME_ROOT_CHANNEL
  AH_RUNTIME_GC_ROOT AH_NIX_GC_ROOTS_DIR AH_NIX_STORE_BIN
)

# 2. A suite started by an agent that Agent Harbor launched (`ah claude` and
#    the like, the normal way agents develop this repository) inherits that
#    agent's session (`ah agent start` builds it; its inherited-variable list
#    is `crates/ah-cli/src/agent/start.rs`).
#    - That session is its id and tenant, its recorder's, command-trace,
#      notification, fork and takeover sockets, its report file and artifacts
#      directory, its monitoring and interception mode, its daemon-spawn
#      hand-off, and the agent binary it pinned (`AH_CLAUDE_BINARY` naming the
#      real `claude`).
#    - A test's `ah` then reports into the developer's live session, or runs
#      the real agent where the test expected none to be configured.
#    - `AH_LOG_FILE` is on this list too: `ah agent start` hands its own log
#      file to the agent it launches (specs/Logging-Guidelines.md §
#      "`AH_LOG_FILE` in a helper `ah` starts"), and that is the developer's
#      real `~/Library/Logs/agent-harbor.log` (or the platform's equivalent).
#      Kept, it outranked every test's `HOME` and `AH_HOME`: a test that faked
#      both still started a daemon with
#      `--log-file ~/Library/Logs/agent-harbor.log`, which
#      scripts/check-test-daemons.sh then failed the run for. The wrapper
#      exports the run's own log; `AH_TEST_LOG_FILE` names another.
AH_SESSION_AH_VARS=(
  AH_LOG_FILE
  AH_SESSION_ID AH_TENANT_ID AH_AGENT_LAUNCHED_BY AH_RECORDER_IPC_SOCKET
  AH_CMDTRACE_SOCKET AH_CMDTRACE_LOG AH_NOTIFICATION_SOCKET
  AH_NOTIFICATION_SINK_SOCKET AH_ANTI_HALT_TAKEOVER AH_SESSION_FORK_SOCKET
  AH_SESSION_REPORT_FILE AH_SESSION_ARTIFACTS_DIR
  AH_DAEMON_SPAWN_PID_FILE AH_DAEMON_SPAWN_OWNER_PID AH_DAEMON_SPAWN_SOCKET
  AH_REQUEST_CAPTURE_ACTIVE AH_MONITORING AH_MONITORING_CAPABILITIES
  AH_COMMAND_RELAY AH_CONTINUOUS_SNAPSHOTS AH_STATIC_INTERCEPT
  AH_STATIC_SYSCALL_INTERCEPTION_METHOD AH_CLAUDE_BINARY
)

# Print, one per line, the name of each variable of the INSTALLED list that is
# set in this environment (set to anything, the empty string included).
#
# Only that list is checked. The session list cannot be: the command-trace
# preload of an agent `ah` launched (`AH_CMDTRACE_SOCKET` with `LD_PRELOAD`)
# puts its socket back into the environment of every process it starts, after
# any `unset`, so a check of it would refuse the wrapper's own runs inside an
# agent session.
ah_installed_vars_set() {
  local name
  for name in "${AH_INSTALLED_AH_VARS[@]}"; do
    if [[ -n "${!name+set}" ]]; then
      printf '%s\n' "$name"
    fi
  done
}
