// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Delivery of `surface=tui` links to the user's primary TUI dashboard (M11,
 * AUL-AREQ2; `specs/Handling-AH-URL-Scheme.md` § "Finding and focusing the
 * hosting window", "Delivery as implemented").
 *
 * The app does not speak the daemon's control socket. It runs
 * `ah tui open … --json` with an argument vector (never a shell line), and
 * the CLI, an attested client of the user's daemon, asks the daemon to push
 * the target to the primary dashboard. The CLI prints one JSON object:
 * `{"outcome":"delivered","dashboard":{…}}` or `{"outcome":"no-primary"}`.
 *
 * Only the link's validated parts become arguments (the parser has already
 * checked the id and the page against the allow-list); the CLI and the daemon
 * check them again against their own alphabets. Focusing the dashboard's
 * window is a separate step, not done here.
 */

import type { ParsedUrl } from './protocol-handler';

/** What running `ah` produced. */
export interface AhRun {
  /** The exit code, or `null` when the process was killed (a timeout). */
  exitCode: number | null;
  stdout: string;
  stderr: string;
}

/** Runs `ah` with an argument vector. The app supplies the real process. */
export type AhRunner = (args: readonly string[]) => Promise<AhRun>;

/** Where a TUI link went. */
export type TuiDelivery =
  /** The primary dashboard was sent the target; `beacon` names it (`ah:<id>`). */
  | { kind: 'delivered'; beacon: string }
  /** No dashboard is running: nothing was sent. */
  | { kind: 'no-primary' }
  /** The CLI or the daemon refused, or could not be reached. */
  | { kind: 'failed'; reason: string };

/**
 * The `ah tui open` arguments for a link the TUI can show, or `null` for a
 * link it cannot (which then opens in the app):
 *
 * - a task: `--task <id>`. A task link with a feedback request is `null`: the
 *   dashboard has no feedback view yet, and an "Open IDE" link is not a
 *   dashboard target at all;
 * - a shared session with its token: `--shared <id> --st <token>`. Without a
 *   token there is nothing to join;
 * - a portal page (and the `account-limits` alias): `--portal <page>`.
 */
export function tuiOpenArgs(action: ParsedUrl): string[] | null {
  switch (action.type) {
    case 'task':
      if (action.feedbackId !== undefined || action.editor !== undefined || action.launchTui) {
        return null;
      }
      return ['tui', 'open', '--json', '--task', action.taskId];
    case 'shared':
      if (!action.token) {
        return null;
      }
      return ['tui', 'open', '--json', '--shared', action.sessionId, '--st', action.token];
    case 'account-limits':
      return ['tui', 'open', '--json', '--portal', 'account-limits'];
    case 'portal':
      return ['tui', 'open', '--json', '--portal', action.page];
  }
}

/**
 * Reads the CLI's answer. The JSON line decides, whatever the exit code (the
 * CLI exits non-zero for `no-primary`, so that a script can tell); without one,
 * the run failed and stderr says why.
 */
export function readDelivery(run: AhRun): TuiDelivery {
  for (const line of run.stdout.split('\n').reverse()) {
    const trimmed = line.trim();
    if (!trimmed.startsWith('{')) {
      continue;
    }
    try {
      const answer: unknown = JSON.parse(trimmed);
      if (typeof answer !== 'object' || answer === null) {
        continue;
      }
      const outcome = (answer as { outcome?: unknown }).outcome;
      if (outcome === 'no-primary') {
        return { kind: 'no-primary' };
      }
      if (outcome === 'delivered') {
        const beacon = (answer as { dashboard?: { title_beacon?: unknown } }).dashboard
          ?.title_beacon;
        return { kind: 'delivered', beacon: typeof beacon === 'string' ? beacon : '' };
      }
    } catch {
      // Not the answer line; keep looking.
    }
  }
  const reason =
    run.exitCode === null
      ? 'ah did not answer in time'
      : run.stderr.trim().split('\n').pop()?.trim() || `ah exited with status ${run.exitCode}`;
  return { kind: 'failed', reason };
}

/**
 * Delivers `action` to the primary dashboard, or returns `null` when the TUI
 * cannot show it (the caller opens it in the app with the parser's notice).
 */
export async function deliverToDashboard(
  action: ParsedUrl,
  run: AhRunner,
): Promise<TuiDelivery | null> {
  const args = tuiOpenArgs(action);
  if (args === null) {
    return null;
  }
  try {
    return readDelivery(await run(args));
  } catch (error) {
    return { kind: 'failed', reason: error instanceof Error ? error.message : String(error) };
  }
}

/**
 * The notification for a link that went to the dashboard or fell back to the
 * app (the fail-soft rule: one notification saying where it went). Fixed
 * text: it never echoes the link.
 */
export function deliveryNotice(delivery: TuiDelivery): string {
  switch (delivery.kind) {
    case 'delivered':
      return 'Opened in your Agent Harbor dashboard.';
    case 'no-primary':
      return 'No dashboard is running; start one with `ah tui`. Opened in the app instead.';
    case 'failed':
      return 'Agent Harbor could not reach your dashboard, so the link opened in the app.';
  }
}
