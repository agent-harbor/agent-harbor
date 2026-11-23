/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Delivery of `surface=tui` links to the primary dashboard (M11, AUL-AREQ2;
 * specs/Handling-AH-URL-Scheme.md § "Delivery as implemented").
 *
 * Mock, justified: `ah` is injected as an {@link AhRunner}. The real one needs
 * a running daemon with a registered dashboard in a terminal, which a unit
 * test cannot have; the daemon side is tested over the real control socket
 * in `crates/ah-server/tests/dashboard_registry_rpc.rs` and
 * `crates/ah-cli/tests/dashboard_lease.rs`. The answers below are the exact
 * JSON lines `ah tui open --json` prints. What is real: the parser, the
 * argument vectors built from its actions, the reading of the answer and the
 * notices.
 */

import { test, expect } from '@playwright/test';
import { parseAgentHarborUrl, type ParsedUrl } from '../protocol-handler';
import {
  deliverToDashboard,
  deliveryNotice,
  readDelivery,
  tuiOpenArgs,
  type AhRun,
} from '../tui-delivery';

function actionOf(url: string): ParsedUrl {
  const result = parseAgentHarborUrl(url, { tuiAvailable: true });
  if (!result.success) throw new Error(`${url} was refused: ${result.error}`);
  return result.action;
}

const DELIVERED =
  '{"outcome":"delivered","dashboard":{"id":"ab12","pid":4242,"session_kind":"local-gui","title_beacon":"ah:ab12"}}';
const NO_PRIMARY = '{"outcome":"no-primary"}';

test.describe('the arguments of ah tui open', () => {
  test('each target the TUI can show becomes an argument vector', () => {
    expect(tuiOpenArgs(actionOf('agent-harbor://task/01JTASK?surface=tui'))).toEqual([
      'tui',
      'open',
      '--json',
      '--task',
      '01JTASK',
    ]);
    expect(
      tuiOpenArgs(actionOf('agent-harbor://shared/session-abc?st=tok.en&surface=tui')),
    ).toEqual(['tui', 'open', '--json', '--shared', 'session-abc', '--st', 'tok.en']);
    expect(tuiOpenArgs(actionOf('agent-harbor://portal/account-limits?surface=tui'))).toEqual([
      'tui',
      'open',
      '--json',
      '--portal',
      'account-limits',
    ]);
    expect(tuiOpenArgs(actionOf('agent-harbor://account-limits?surface=tui'))).toEqual([
      'tui',
      'open',
      '--json',
      '--portal',
      'account-limits',
    ]);
  });

  test('targets the dashboard cannot show open in the app', () => {
    // No feedback view in the TUI yet.
    expect(tuiOpenArgs(actionOf('agent-harbor://task/01JTASK?feedback=fb-1&surface=tui'))).toBe(
      null,
    );
    // Nothing to join without a token.
    expect(tuiOpenArgs(actionOf('agent-harbor://shared/session-abc?surface=tui'))).toBe(null);
  });

  test('the parser sends a tui link to the dashboard only when one may be available', () => {
    const asTui = parseAgentHarborUrl('agent-harbor://portal/account-limits?surface=tui', {
      tuiAvailable: true,
    });
    expect(asTui.success && asTui.surface).toBe('tui');
    const without = parseAgentHarborUrl('agent-harbor://portal/account-limits?surface=tui');
    expect(without.success && without.surface).toBe('app');
    expect(without.success && without.notice?.code).toBe('tui-unavailable');
  });
});

test.describe('the answer of ah tui open', () => {
  const run = (stdout: string, exitCode: number | null = 0, stderr = ''): AhRun => ({
    exitCode,
    stdout,
    stderr,
  });

  test('delivered names the dashboard', () => {
    expect(readDelivery(run(`${DELIVERED}\n`))).toEqual({
      kind: 'delivered',
      beacon: 'ah:ab12',
    });
  });

  test('no-primary is read from the JSON line even though ah exits non-zero', () => {
    expect(
      readDelivery(run(`${NO_PRIMARY}\n`, 1, 'Error: No dashboard is running; start one with `ah tui`')),
    ).toEqual({ kind: 'no-primary' });
  });

  test('without an answer line the run failed, with the last line of stderr', () => {
    expect(readDelivery(run('', 1, 'warning: x\nError: the daemon refused (busy): …\n'))).toEqual({
      kind: 'failed',
      reason: 'Error: the daemon refused (busy): …',
    });
    expect(readDelivery(run('', null))).toEqual({
      kind: 'failed',
      reason: 'ah did not answer in time',
    });
    expect(readDelivery(run('{"outcome":"raise-anything"}\n', 0)).kind).toBe('failed');
  });
});

test.describe('delivery', () => {
  test('runs ah once with the target and reports where the link went', async () => {
    const calls: (readonly string[])[] = [];
    const delivery = await deliverToDashboard(
      actionOf('agent-harbor://task/01JTASK?surface=tui'),
      async args => {
        calls.push(args);
        return { exitCode: 0, stdout: DELIVERED, stderr: '' };
      },
    );
    expect(calls).toEqual([['tui', 'open', '--json', '--task', '01JTASK']]);
    expect(delivery).toEqual({ kind: 'delivered', beacon: 'ah:ab12' });
  });

  test('a target the TUI cannot show runs nothing', async () => {
    let ran = false;
    const delivery = await deliverToDashboard(
      actionOf('agent-harbor://task/01JTASK?feedback=fb-1&surface=tui'),
      async () => {
        ran = true;
        return { exitCode: 0, stdout: DELIVERED, stderr: '' };
      },
    );
    expect(delivery).toBe(null);
    expect(ran).toBe(false);
  });

  test('ah that cannot be started is a failure, not an exception', async () => {
    const delivery = await deliverToDashboard(
      actionOf('agent-harbor://portal/account-limits?surface=tui'),
      async () => {
        throw new Error('spawn ah ENOENT');
      },
    );
    expect(delivery).toEqual({ kind: 'failed', reason: 'spawn ah ENOENT' });
  });

  test('every outcome has a notice, none of which echoes the link', () => {
    for (const delivery of [
      { kind: 'delivered', beacon: 'ah:ab12' },
      { kind: 'no-primary' },
      { kind: 'failed', reason: 'agent-harbor://evil' },
    ] as const) {
      const notice = deliveryNotice(delivery);
      expect(notice.length).toBeGreaterThan(0);
      expect(notice).not.toContain('agent-harbor://');
    }
    expect(deliveryNotice({ kind: 'no-primary' })).toContain('ah tui');
  });
});
