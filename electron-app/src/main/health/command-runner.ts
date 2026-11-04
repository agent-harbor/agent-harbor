/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The production command runner of the Health page (M9): spawns `ah` without a shell,
 * collects its stdout up to a cap, and discards its stderr. The stderr is dropped on
 * purpose: a diagnostic may carry a path or a token, and the page shows only the reply's
 * allow-listed fields. Killing is the controller's call (its 120 s timeout), and the
 * child is killed with SIGKILL so a hung `ah` does not outlive the page.
 *
 * No `electron` import: this module is exercised through the controller's tests and
 * started by `health-window.ts`.
 */

import { spawn } from 'child_process';

import type { CommandResult, RunningCommand } from './health-model';

/** The most stdout kept from one command. A reply is a few kilobytes. */
export const HEALTH_MAX_STDOUT_BYTES = 256 * 1024;

/** Spawn `program` with `args` and return the handle the controller awaits and may kill. */
export function spawnHealthCommand(program: string, args: readonly string[]): RunningCommand {
  const child = spawn(program, [...args], {
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  });

  let stdout = '';
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', (chunk: string) => {
    if (stdout.length < HEALTH_MAX_STDOUT_BYTES) {
      stdout += chunk.slice(0, HEALTH_MAX_STDOUT_BYTES - stdout.length);
    }
  });
  // Drained so the child never blocks on a full pipe; never read.
  child.stderr.resume();

  const done = new Promise<CommandResult>(resolve => {
    child.once('error', (error: Error) => {
      resolve({ kind: 'spawn-failed', reason: error.message });
    });
    child.once('close', (code: number | null) => {
      resolve({ kind: 'exited', code, stdout });
    });
  });

  return {
    done,
    kill: () => {
      child.kill('SIGKILL');
    },
  };
}
