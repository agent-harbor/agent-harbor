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
