// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * A session popup or an account switch that arrives from an OS link (M9e;
 * `specs/Intents.md` § "Open a session popup" and "Switch a session's
 * account"). The link is decided in `index.ts`; the decided intent goes to the
 * session's live viewers through the daemon, and when no viewer takes it the
 * task page opens with the popup named by `?panel=`.
 *
 * As `tui-delivery.ts` does, the app does not speak the daemon's control
 * socket. It runs `ah session popup` or `ah session switch-account` with an
 * argument vector (never a shell line), and reads the one JSON line the CLI
 * prints: `{"outcome":"delivered"}` or `{"outcome":"no-viewer"}`.
 *
 * A version popup goes to a viewer like the others: the TUI viewers have one
 * (SVSB-AREQ12). Only the WebUI has none, so with no viewer the link opens the
 * task page with no popup, the defined fallback.
 */

import type { Intent } from './intent-resolver';
import type { AhRun, AhRunner } from './tui-delivery';

/** The two intent forms this module delivers. */
export type SessionIntent = Extract<Intent, { form: 'session.open-popup' | 'account.switch' }>;

/** Whether a parsed intent is one of the session forms this module handles. */
export function isSessionIntent(intent: Intent): intent is SessionIntent {
  return intent.form === 'session.open-popup' || intent.form === 'account.switch';
}

/** Where a session intent went. */
export type SessionIntentDelivery =
  /** A live viewer took the intent. */
  | { kind: 'delivered' }
  /** No viewer is live (or the intent has no viewer): open the task page. */
  | { kind: 'no-viewer' }
  /** The CLI or the daemon refused, or could not be reached: open the task page. */
  | { kind: 'failed'; reason: string };

/**
 * The `ah` arguments that deliver `intent` to the session's viewers, or `null`
 * for a form this module does not deliver.
 */
export function sessionIntentArgs(intent: Intent): string[] | null {
  switch (intent.form) {
    case 'session.open-popup':
      return ['session', 'popup', intent.session, intent.popup];
    case 'account.switch':
      return intent.to === undefined
        ? ['session', 'switch-account', intent.session]
        : ['session', 'switch-account', intent.session, '--to', intent.to];
    default:
      return null;
  }
}

/**
 * The task page a session intent falls back to: `/tasks/<session>`, with
 * `?panel=` naming the popup (`cost`, `context` or `account`). The account
 * switch opens the account panel. The version popup opens the page with no
 * panel, since the WebUI has no version popup (the fallback is the page only).
 */
export function taskPageRoute(intent: SessionIntent): string {
  const session = encodeURIComponent(intent.session);
  if (intent.form === 'account.switch') return `/tasks/${session}?panel=account`;
  if (intent.popup === 'version') return `/tasks/${session}`;
  return `/tasks/${session}?panel=${intent.popup}`;
}

/**
 * Reads the CLI's answer. The JSON line decides, whatever the exit code; without
 * one, the run failed and stderr says why.
 */
export function readSessionIntentDelivery(run: AhRun): SessionIntentDelivery {
  for (const line of run.stdout.split('\n').reverse()) {
    const trimmed = line.trim();
    if (!trimmed.startsWith('{')) continue;
    let answer: unknown;
    try {
      answer = JSON.parse(trimmed);
    } catch {
      continue;
    }
    const outcome = (answer as { outcome?: unknown }).outcome;
    if (outcome === 'delivered') return { kind: 'delivered' };
    if (outcome === 'no-viewer') return { kind: 'no-viewer' };
  }
  const reason = run.stderr.trim() || `exit ${run.exitCode ?? 'killed'}`;
  return { kind: 'failed', reason };
}

/**
 * The route a session intent opens when no viewer took it, or `null` when a
 * live viewer did. A `no-viewer` answer and a failed delivery both fall back to
 * the task page (Intents.md, Does), which opens at the popup's panel.
 */
export function fallbackRoute(
  intent: SessionIntent,
  delivery: SessionIntentDelivery,
): string | null {
  return delivery.kind === 'delivered' ? null : taskPageRoute(intent);
}

/** Delivers `intent` to the session's viewers through `ah`. */
export async function deliverSessionIntent(
  intent: SessionIntent,
  run: AhRunner,
): Promise<SessionIntentDelivery> {
  const args = sessionIntentArgs(intent);
  if (args === null) return { kind: 'failed', reason: 'not a session intent' };
  try {
    return readSessionIntentDelivery(await run(args));
  } catch (error) {
    return { kind: 'failed', reason: error instanceof Error ? error.message : String(error) };
  }
}

/**
 * A value as `ah config get` prints it: a string JSON-encoded (`"open"`),
 * anything else as printed.
 */
function configValue(printed: string): string {
  try {
    const value: unknown = JSON.parse(printed);
    return typeof value === 'string' ? value : printed;
  } catch {
    return printed;
  }
}

/** The link-policy key (`specs/Intents.md` § Open a session popup). */
const SESSION_POPUP_KEY = 'intents.from-links.session-popup';

/**
 * What `ah config get` prints, with exit status 1, for a key no layer sets
 * (`crates/ah-cli/src/config_commands.rs`).
 */
const UNSET_ANSWER = `Configuration key '${SESSION_POPUP_KEY}' not found`;

/**
 * The `intents.from-links.session-popup` setting, read through `ah config get`.
 * A key no layer sets is its default, `open` (Intents.md). Anything else but
 * `open` (an unreadable value, a failed run) fails closed to `ask`, which costs
 * the user one confirmation.
 */
export async function readSessionPopupPolicy(run: AhRunner): Promise<'open' | 'ask'> {
  try {
    const result = await run(['config', 'get', SESSION_POPUP_KEY]);
    const answer = result.stdout.trim();
    if (result.exitCode === 0) return configValue(answer) === 'open' ? 'open' : 'ask';
    return result.exitCode === 1 && answer === UNSET_ANSWER ? 'open' : 'ask';
  } catch {
    return 'ask';
  }
}
