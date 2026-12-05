/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session popups and account switches from OS links (M9e;
 * specs/Intents.md § "Open a session popup", "Switch a session's account").
 *
 * Mock, justified: `ah` is injected as an AhRunner. The real delivery needs a
 * running daemon with a live viewer in a terminal, which a unit test cannot
 * have; the daemon side is tested over the real control socket in
 * crates/ah-cli/tests/dashboard_lease.rs, and the CLI's answer is the JSON
 * these tests read.
 */

import { test, expect } from '@playwright/test';
import type { Intent } from '../intent-resolver';
import type { AhRun, AhRunner } from '../tui-delivery';
import {
  deliverSessionIntent,
  fallbackRoute,
  readSessionIntentDelivery,
  readSessionPopupPolicy,
  sessionIntentArgs,
  taskPageRoute,
  type SessionIntent,
} from '../session-intent';
import {
  ANSWER_TIMEOUT_MS,
  ARMING_DELAY_MS,
  OsConfirmationGate,
  askOsConfirmation,
  classifyAnswer,
} from '../session-intent-confirm';

const SESSION = 'S1';

const popup = (name: 'cost' | 'context' | 'account' | 'version'): SessionIntent => ({
  form: 'session.open-popup',
  session: SESSION,
  popup: name,
});

const run = (stdout: string, exitCode: number | null = 0, stderr = ''): AhRun => ({
  exitCode,
  stdout,
  stderr,
});

test.describe('the arguments of the session commands', () => {
  test('a popup names its session and popup', () => {
    expect(sessionIntentArgs(popup('cost'))).toEqual(['session', 'popup', SESSION, 'cost']);
  });

  test('an account switch names its session, and its account when the link does', () => {
    const switchAccount: Intent = { form: 'account.switch', session: SESSION };
    expect(sessionIntentArgs(switchAccount)).toEqual(['session', 'switch-account', SESSION]);
    const named: Intent = { form: 'account.switch', session: SESSION, to: 'acct-2' };
    expect(sessionIntentArgs(named)).toEqual([
      'session',
      'switch-account',
      SESSION,
      '--to',
      'acct-2',
    ]);
  });

  test('a form that is not a session intent has no arguments', () => {
    const open: Intent = { form: 'open-page', target: 'task', id: 'T1' };
    expect(sessionIntentArgs(open)).toBeNull();
  });
});

test.describe('the task page a session intent falls back to', () => {
  test('the popup names its panel', () => {
    expect(taskPageRoute(popup('cost'))).toBe(`/tasks/${SESSION}?panel=cost`);
    expect(taskPageRoute(popup('context'))).toBe(`/tasks/${SESSION}?panel=context`);
    expect(taskPageRoute(popup('account'))).toBe(`/tasks/${SESSION}?panel=account`);
  });

  test('the version popup opens the page with no panel', () => {
    expect(taskPageRoute(popup('version'))).toBe(`/tasks/${SESSION}`);
  });

  test('an account switch opens the account panel', () => {
    expect(taskPageRoute({ form: 'account.switch', session: SESSION })).toBe(
      `/tasks/${SESSION}?panel=account`,
    );
  });
});

test.describe('the fallback of a session intent', () => {
  // Intents.md (Does) and Handling-AH-URL-Scheme.md (No viewer): with no live viewer
  // the app opens the session's task page at its panel; a delivered intent opens nothing.
  test('no viewer opens the task page at the panel the popup names', () => {
    expect(fallbackRoute(popup('cost'), { kind: 'no-viewer' })).toBe(
      `/tasks/${SESSION}?panel=cost`,
    );
    expect(fallbackRoute(popup('context'), { kind: 'no-viewer' })).toBe(
      `/tasks/${SESSION}?panel=context`,
    );
    expect(fallbackRoute({ form: 'account.switch', session: SESSION }, { kind: 'no-viewer' })).toBe(
      `/tasks/${SESSION}?panel=account`,
    );
  });

  test('a delivered intent opens no page', () => {
    expect(fallbackRoute(popup('cost'), { kind: 'delivered' })).toBeNull();
  });

  test('a failed delivery falls back to the task page as well', () => {
    expect(fallbackRoute(popup('cost'), { kind: 'failed', reason: 'ah is missing' })).toBe(
      `/tasks/${SESSION}?panel=cost`,
    );
  });
});

test.describe('the answer of the session commands', () => {
  test('a delivered answer and a no-viewer answer are read from the JSON line', () => {
    expect(readSessionIntentDelivery(run('{"outcome":"delivered","viewer_id":"v1"}\n'))).toEqual({
      kind: 'delivered',
    });
    expect(readSessionIntentDelivery(run('{"outcome":"no-viewer"}\n'))).toEqual({
      kind: 'no-viewer',
    });
  });

  test('noise before the JSON line does not decide', () => {
    expect(readSessionIntentDelivery(run('warning: x\n{"outcome":"no-viewer"}\n'))).toEqual({
      kind: 'no-viewer',
    });
  });

  test('without a JSON line the run failed, and stderr says why', () => {
    expect(readSessionIntentDelivery(run('', 1, 'cannot connect to the daemon'))).toEqual({
      kind: 'failed',
      reason: 'cannot connect to the daemon',
    });
  });
});

test.describe('delivery', () => {
  test('a popup runs the session command and reads its answer', async () => {
    const calls: string[][] = [];
    const runner: AhRunner = async args => {
      calls.push([...args]);
      return run('{"outcome":"delivered","viewer_id":"v1"}\n');
    };
    expect(await deliverSessionIntent(popup('cost'), runner)).toEqual({ kind: 'delivered' });
    expect(calls).toEqual([['session', 'popup', SESSION, 'cost']]);
  });

  test('a version popup is delivered to a viewer like the others', async () => {
    const calls: string[][] = [];
    const runner: AhRunner = async args => {
      calls.push([...args]);
      return run('{"outcome":"delivered","viewer_id":"v1"}\n');
    };
    expect(await deliverSessionIntent(popup('version'), runner)).toEqual({ kind: 'delivered' });
    expect(calls).toEqual([['session', 'popup', SESSION, 'version']]);
  });

  test('a runner that throws is a failed delivery, not an error', async () => {
    const runner: AhRunner = async () => {
      throw new Error('ah is missing');
    };
    expect(await deliverSessionIntent(popup('cost'), runner)).toEqual({
      kind: 'failed',
      reason: 'ah is missing',
    });
  });
});

test.describe('the popup policy of links', () => {
  const policy =
    (result: AhRun | Error): AhRunner =>
    async () => {
      if (result instanceof Error) throw result;
      return result;
    };

  test('only the answer open lets a link run', async () => {
    expect(await readSessionPopupPolicy(policy(run('open\n')))).toBe('open');
    expect(await readSessionPopupPolicy(policy(run('ask\n')))).toBe('ask');
  });

  // Intents.md § Open a session popup: the key's default is `open`. With no
  // layer setting it, `ah config get` answers that the key is not found.
  // `ah config get` prints a string value JSON-encoded: `"open"`, `"ask"`.
  test('a quoted value reads as the value', async () => {
    expect(await readSessionPopupPolicy(policy(run('"open"\n')))).toBe('open');
    expect(await readSessionPopupPolicy(policy(run('"ask"\n')))).toBe('ask');
    expect(await readSessionPopupPolicy(policy(run('"garbage"\n')))).toBe('ask');
  });

  test('an unset key is the default, open', async () => {
    const unset = run("Configuration key 'intents.from-links.session-popup' not found\n", 1);
    expect(await readSessionPopupPolicy(policy(unset))).toBe('open');
    // Another key's answer, or the same answer on success, is not this key unset.
    const other = run("Configuration key 'some.other.key' not found\n", 1);
    expect(await readSessionPopupPolicy(policy(other))).toBe('ask');
  });

  test('anything else fails closed to ask', async () => {
    expect(await readSessionPopupPolicy(policy(run('', 1)))).toBe('ask');
    expect(await readSessionPopupPolicy(policy(run('garbage\n')))).toBe('ask');
    expect(await readSessionPopupPolicy(policy(new Error('no ah')))).toBe('ask');
  });
});

test.describe('the confirmation timing', () => {
  test('a confirm within the arming delay is refused', () => {
    expect(classifyAnswer('confirm', 1_000, 1_000 + ARMING_DELAY_MS - 1)).toBe('refused-early');
  });

  test('a confirm after the arming delay runs the intent', () => {
    expect(classifyAnswer('confirm', 1_000, 1_000 + ARMING_DELAY_MS)).toBe('confirmed');
  });

  test('a confirm after the timeout is a timeout', () => {
    expect(classifyAnswer('confirm', 1_000, 1_000 + ANSWER_TIMEOUT_MS)).toBe('timed-out');
  });

  test('a cancel is a cancel, and a late one still times out', () => {
    expect(classifyAnswer('cancel', 1_000, 2_000)).toBe('cancelled');
    expect(classifyAnswer('cancel', 1_000, 1_000 + ANSWER_TIMEOUT_MS)).toBe('timed-out');
  });

  test('one confirmation is open at a time, and a timed-out one no longer counts', () => {
    const gate = new OsConfirmationGate();
    expect(gate.open(0)).toBe(true);
    expect(gate.open(1_000)).toBe(false);
    expect(gate.open(ANSWER_TIMEOUT_MS)).toBe(true);
    gate.close();
    expect(gate.isOpen(ANSWER_TIMEOUT_MS)).toBe(false);
  });

  test('a second intent while one is open is refused without showing a dialog', async () => {
    const gate = new OsConfirmationGate();
    expect(gate.open(0)).toBe(true);
    let shown = false;
    const outcome = await askOsConfirmation(
      gate,
      () => 1_000,
      async () => {
        shown = true;
        return 'confirm';
      },
    );
    expect(outcome).toBe('busy');
    expect(shown).toBe(false);
  });
});
