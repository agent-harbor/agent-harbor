/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared utilities for execution strategies.
 */

/**
 * Parse a shell-style ACP agent command string into binary + args.
 *
 * Splits the string by whitespace. The first token is the binary name,
 * the remaining tokens are arguments.
 *
 * @param cmd - Shell-style command string (e.g., "mock-agent --scenario foo.yaml")
 * @returns Object with `binary` and `args` suitable for `acpStdioLaunchCommand`
 */
export function parseAcpCmd(cmd: string): { binary: string; args: string[] } {
  const parts = cmd.trim().split(/\s+/);
  const binary = parts[0] ?? cmd;
  const args = parts.slice(1);
  return { binary, args };
}

/**
 * Build optional agent settings for task requests.
 *
 * Omitting the model is semantically different from passing a placeholder:
 * launcher agents such as Codex use their native configured default when the
 * REST request has no `settings.model`, while a present value is forwarded as
 * an explicit `--model` selection.
 */
export function buildAgentSettingsFields(model?: string): {
  settings?: Record<string, unknown>;
} {
  const trimmed = model?.trim();
  return trimmed ? { settings: { model: trimmed } } : {};
}

/**
 * Execution-mode inputs shared by every strategy's `createTaskRequest`.
 */
export interface ExecutionModeConfig {
  /** Working copy mode string as accepted by the REST contract. */
  workingCopyMode: string;
  /** Operator's explicit "run without a sandbox" choice. */
  noSandbox?: boolean;
}

/**
 * Build the execution-mode fields (`working_copy_mode` and `sandbox`) for a
 * task-creation request from the operator's explicit configuration.
 *
 * This centralizes the mapping so all three strategies (ONE_OFF, PLANNING,
 * CURATED_BACKLOG) stay consistent.
 *
 * Sandbox representation: the REST `CreateTaskRequest` contract has no way to
 * *explicitly* say "disabled" — `SandboxConfig` has no `profile` field and
 * `SandboxMode` has no `disabled` variant. Per the executor
 * (`crates/ah-core/src/agent_executor.rs`), launcher/ACP agents are launched
 * with `--no-sandbox` by default and only enable the sandbox when an explicit
 * `sandbox` config is present. Therefore the canonical, contract-accepted way
 * to guarantee "no sandbox" is to **omit** the `sandbox` field. When the
 * operator did not request `--no-sandbox`, we likewise omit it and leave
 * sandbox handling to the daemon defaults.
 *
 * The `noSandbox` intent is still threaded explicitly through the config so the
 * operator's choice is recorded end-to-end and locked by tests, rather than
 * relied upon as an accidental default.
 */
export function buildExecutionModeFields(config: ExecutionModeConfig): {
  working_copy_mode: string;
} {
  // `working_copy_mode` is always emitted explicitly.
  // `sandbox` is intentionally omitted (see doc comment) — for both the
  // no-sandbox case and the default case the contract representation is the
  // same (field absent), which yields `--no-sandbox` for launcher agents.
  return {
    working_copy_mode: config.workingCopyMode,
  };
}
