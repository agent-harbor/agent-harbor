<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Linux-Local Real ACP Adapter Activation Proof

## Scope

`installed_version_real_adapter_activation` is a Linux-local integration proof
for installed-version activation with real third-party ACP adapters and a
mocked LLM. It uses the existing ACP scenario harness and
`tests/scenarios/e2e/multi_turn_basic.yaml` so the real adapter process talks
ACP to the test client, receives scripted LLM responses from `llm-api-proxy`,
requests real tool execution, and must satisfy the scenario's file write/read
assertions.

The test requires the Nix dev-shell real adapter binaries for OpenCode
(`opencode-local`), Codex (`codex-acp`), and Claude
(`claude-agent-acp` or `claude-code-acp`). A configured adapter is never skipped:
missing binaries fail the test with a dev-shell prerequisite error.

## Activation Model

The test creates two package-manager-owned immutable installed roots outside
the activation store:

- `N`: `2026.05.27-real-acp-n`
- `N+1`: `2026.05.27-real-acp-n-plus-1`

Each root contains:

- `bin/ah`, copied from the workspace-built CLI so
  `ah daemon activate-installed-version --storage-mode external-immutable`
  validates the installed root with the public command contract.
- Wrapper payloads for `opencode-local`, `codex-acp`,
  `claude-agent-acp`, and `claude-code-acp`. Each wrapper logs the selected
  wrapper version plus `AH_ACTIVATION_STORE`, `AH_RUNTIME_ROOT`,
  `AH_RUNTIME_VERSION`, and `AH_RUNTIME_ROOT_CHANNEL`, then execs the real
  adapter binary resolved before the test prepends stable launchers to `PATH`.

Agent launches go through copies of
`packaging/nfpm/launchers/agent-harbor-launcher` named as each stable adapter
entry point. This exercises the production native Linux launcher semantics:
new adapter processes resolve the activation-store current pointer, export
runtime metadata, and then exec the versioned payload.

For each adapter, the test:

1. Activates `N` as an external immutable installed version.
2. Starts a real adapter process through the stable launcher and runs turn 1 of
   `multi_turn_basic.yaml`.
3. While that adapter session is still live, activates `N+1`.
4. Continues the same session through turn 2, proving the old process remains
   usable after activation and still satisfies the existing tool/file
   assertions.
5. Starts a new session through the stable launcher and proves the wrapper log
   records `N+1` for the new adapter process.

## Evidence

The primary evidence is the Rust test result plus the wrapper launch log in the
test temp directory. The log records which stable launcher payload ran and the
runtime metadata exported by the production launcher. Scenario assertions remain
owned by the ACP harness, including expected tool-call updates and filesystem
effects from `multi_turn_basic.yaml`.

## Non-goals

This is not a package-manager upgrade test. It does not install DEB, RPM, APK,
Pacman, Homebrew, MSI, NSIS, AppImage, or app-bundle artifacts. It does not run
inside Docker, Incus, a VM, macOS, or Windows. It does not cover package-manager
rollback fault injection, prepared guest restore behavior, daemon service-manager
handoff, or the full M6/M7 release gates. Those remain tracked in
`specs/Public/Installed-Version-Activation.milestones.org`.
