// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The host's half of per-viewer status row content (protocol 1.4,
 * specs/Plugin-Framework.md § Per-viewer slot content): the host keeps each
 * viewer's open of a status row widget per tenant, delivers opens and closes to
 * the plugin's tenant-tier worker as `open` / `close` contribution events (an
 * open that arrives while the workers start reaches the worker once it has
 * activated, as the server replays the kept opens right after `hello`), and
 * relays a `slot/upsert` addressed to a viewer only while that viewer has the
 * widget open.
 *
 * The `serve.ts` cases run the real host process with the `ci-status` fixture,
 * which answers an open with `CI <session> <view>` addressed to that viewer.
 * Nothing is mocked: the supervisor's side is played by writing the lines it
 * writes to the host's stdin. The server's half is in
 * `crates/ah-rest-server/src/plugin_frames.rs`, the viewer's in
 * `crates/ah-tui/tests/status_row_contributed_widgets.rs`.
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { appendFileSync, existsSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { validateMessage } from '../src/protocol.js';
import {
  MAX_KEPT_OPENS,
  ViewerOpens,
  closeEvent,
  isViewerId,
  openEvent,
  parseViewerClose,
  parseViewerOpen,
} from '../src/viewer-opens.js';
import { fixturePluginsDir } from './helpers.js';

// A child process with real worker threads on a loaded host.
vi.setConfig({ testTimeout: 120_000 });

const WIDGET = 'ci-status:ci';
const VIEWER_A = 'v-0123456789abcdef0123456789abcdef';
const VIEWER_B = 'v-fedcba9876543210fedcba9876543210';

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-viewer-slots-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

// ---- the kept opens -----------------------------------------------------------

describe('the opens the host keeps', () => {
  it('reads only an open of the protocol shape', () => {
    const good = { contributionId: WIDGET, viewer: VIEWER_A, session: 's-1', view: 'native-live' };
    expect(parseViewerOpen('t1', good)).toEqual({ tenant: 't1', ...good });
    for (const bad of [
      undefined,
      { ...good, viewer: 'has space' },
      { ...good, viewer: 'x'.repeat(65) },
      { ...good, viewer: 7 },
      { ...good, session: '' },
      { ...good, session: 's'.repeat(257) },
      { ...good, view: 'sideways' },
      { ...good, contributionId: '' },
      { ...good, contributionId: 'c'.repeat(257) },
    ]) {
      expect(parseViewerOpen('t1', bad), JSON.stringify(bad)).toBeUndefined();
    }
    expect(parseViewerClose({ contributionId: WIDGET, viewer: VIEWER_A })).toEqual({
      contributionId: WIDGET,
      viewer: VIEWER_A,
    });
    expect(parseViewerClose({ contributionId: WIDGET })).toBeUndefined();
    expect(isViewerId('v-a_B-9')).toBe(true);
    expect(isViewerId('')).toBe(false);
  });

  it('keeps one open per tenant, widget and viewer and tells each worker its own', () => {
    const opens = new ViewerOpens();
    const open = (tenant: string, viewer: string, session: string, contributionId = WIDGET) => ({
      tenant,
      contributionId,
      viewer,
      session,
      view: 'post-record' as const,
    });
    expect(opens.open(open('t1', VIEWER_A, 's-1'))).toBe(true);
    // The same open again tells the plugin nothing new.
    expect(opens.open(open('t1', VIEWER_A, 's-1'))).toBe(false);
    // Another session is news.
    expect(opens.open(open('t1', VIEWER_A, 's-2'))).toBe(true);
    expect(opens.open(open('t2', VIEWER_A, 's-9'))).toBe(true);
    expect(opens.open(open('t1', VIEWER_B, 's-3', 'other:w'))).toBe(true);

    expect(opens.forWorker('ci-status', 't1')).toEqual([open('t1', VIEWER_A, 's-2')]);
    expect(opens.forWorker('ci-status', 't2')).toEqual([open('t2', VIEWER_A, 's-9')]);
    expect(opens.isOpen('t1', WIDGET, VIEWER_A)).toBe(true);
    expect(opens.isOpen('t2', WIDGET, VIEWER_B)).toBe(false);
    expect(opens.close('t1', WIDGET, VIEWER_A)).toBe(true);
    expect(opens.close('t1', WIDGET, VIEWER_A)).toBe(false);
    expect(opens.isOpen('t1', WIDGET, VIEWER_A)).toBe(false);
    expect(opens.isOpen('t2', WIDGET, VIEWER_A)).toBe(true);

    expect(openEvent(open('t1', VIEWER_A, 's-1'))).toEqual({
      contributionId: WIDGET,
      surface: 'tui',
      type: 'open',
      value: { viewer: VIEWER_A, session: 's-1', view: 'post-record' },
    });
    expect(closeEvent(WIDGET, VIEWER_A)).toEqual({
      contributionId: WIDGET,
      surface: 'tui',
      type: 'close',
      value: { viewer: VIEWER_A },
    });
  });

  it('evicts the least recently opened beyond the limit', () => {
    const opens = new ViewerOpens(3);
    const open = (viewer: string) => ({
      tenant: 't1',
      contributionId: WIDGET,
      viewer,
      session: 's',
      view: 'activity' as const,
    });
    for (let i = 0; i < 100; i++) opens.open(open(`v-${i}`));
    expect(opens.size).toBe(3);
    expect(opens.isOpen('t1', WIDGET, 'v-99')).toBe(true);
    expect(opens.isOpen('t1', WIDGET, 'v-96')).toBe(false);
    expect(MAX_KEPT_OPENS).toBe(1024);
  });
});

// ---- serve.ts -------------------------------------------------------------------

interface Upsert {
  viewer?: string;
  text: string;
}

/** The real host process over the status-widget fixture, and its widget upserts. */
function serveWidget(): {
  child: ChildProcessWithoutNullStreams;
  upserts: Upsert[];
  stderr: () => string;
  ready: Promise<void>;
  send: (msg: unknown) => void;
} {
  const repo = fileURLToPath(new URL('../../../', import.meta.url));
  const tsx = join(repo, 'node_modules/.bin/tsx');
  expect(existsSync(tsx), `the repository's tsx (${tsx}); run yarn install`).toBe(true);
  const child = spawn(tsx, [fileURLToPath(new URL('../src/serve.ts', import.meta.url))], {
    env: {
      ...process.env,
      AH_PLUGIN_HOST_PLUGINS_DIR: fixturePluginsDir('plugins-status-widget'),
    },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  let stderr = '';
  child.stderr.on('data', (d: Buffer) => {
    stderr += d.toString();
    log(`stderr: ${d.toString().trimEnd()}`);
  });
  const upserts: Upsert[] = [];
  const ready = new Promise<void>((resolve, reject) => {
    child.on('exit', code => reject(new Error(`serve.ts exited with ${code} before ready`)));
    createInterface({ input: child.stdout }).on('line', line => {
      log(`stdout: ${line}`);
      const msg = JSON.parse(line) as { method: string; params: Record<string, unknown> };
      if (msg.method === 'slot/upsert' && msg.params['contributionId'] === WIDGET) {
        // Every relayed upsert is a valid protocol message.
        expect(validateMessage({ method: msg.method, params: msg.params }).valid).toBe(true);
        const forms = msg.params['forms'] as { text: string }[];
        upserts.push({
          ...(typeof msg.params['viewer'] === 'string' ? { viewer: msg.params['viewer'] } : {}),
          text: forms[0]?.text ?? '',
        });
      } else if (msg.method === 'ready') {
        resolve();
      }
    });
  });
  const send = (msg: unknown) => {
    log(`stdin: ${JSON.stringify(msg)}`);
    child.stdin.write(`${JSON.stringify(msg)}\n`);
  };
  return { child, upserts, stderr: () => stderr, ready, send };
}

/** The `contribution/open` line the supervisor writes for a viewer's open. */
function openLine(viewer: string, session: string, view: string, tenant = 't1', widget = WIDGET) {
  return {
    method: 'contribution/open',
    tenant,
    params: {
      contributionId: widget,
      surface: 'tui',
      viewer,
      box: { w: 120, h: 1 },
      session,
      view,
    },
  };
}

/** The `contribution/close` line the supervisor writes for a viewer's close. */
function closeLine(viewer: string, tenant = 't1') {
  return { method: 'contribution/close', tenant, params: { contributionId: WIDGET, viewer } };
}

/** A `contribution/event` action the fixture reacts to. */
function actionLine(name: string) {
  return {
    method: 'contribution/event',
    tenant: 't1',
    params: { contributionId: WIDGET, surface: 'tui', event: { type: 'action', name } },
  };
}

async function until(pred: () => boolean, what: string): Promise<void> {
  const deadline = Date.now() + 60_000;
  while (!pred()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await new Promise(r => setTimeout(r, 20));
  }
}

const addressed = (upserts: Upsert[]) => upserts.filter(u => u.viewer !== undefined);

describe('serve.ts tells a widget its viewers and relays content addressed to them', () => {
  it('an open before activate, a change of view and an unchanged re-open', async () => {
    const host = serveWidget();
    try {
      // As the supervisor replays the kept opens right after `hello`.
      const replay = openLine(VIEWER_A, 's-alpha', 'native-live');
      expect(validateMessage({ method: replay.method, params: replay.params }).valid).toBe(true);
      host.send(replay);
      await host.ready;
      await until(() => addressed(host.upserts).length >= 1, "viewer A's content");
      expect(addressed(host.upserts)).toEqual([
        { viewer: VIEWER_A, text: 'CI s-alpha native-live' },
      ]);

      // A second viewer of another session, then A switches to the Activity view.
      host.send(openLine(VIEWER_B, 's-beta', 'post-record'));
      host.send(openLine(VIEWER_A, 's-alpha', 'activity'));
      await until(() => addressed(host.upserts).length >= 3, 'the second viewer and the view');
      expect(addressed(host.upserts).slice(1)).toEqual([
        { viewer: VIEWER_B, text: 'CI s-beta post-record' },
        { viewer: VIEWER_A, text: 'CI s-alpha activity' },
      ]);

      // The same open again is not delivered: no new content.
      host.send(openLine(VIEWER_A, 's-alpha', 'activity'));
      host.send(actionLine('address-stranger'));
      await until(
        () => host.stderr().includes('for a viewer that has not opened it'),
        'the stranger dropped',
      );
      expect(addressed(host.upserts)).toHaveLength(3);
    } finally {
      host.child.kill('SIGTERM');
    }
  });

  it('a closed viewer, another tenant and an undeclared widget are told nothing', async () => {
    const host = serveWidget();
    try {
      await host.ready;
      host.send(openLine(VIEWER_A, 's-alpha', 'native-live'));
      host.send(openLine(VIEWER_B, 's-beta', 'native-live'));
      await until(() => addressed(host.upserts).length >= 2, 'both viewers');

      // Neither tenant t2 (which has not enabled the plugin), a widget the
      // manifest does not declare, nor an open of another shape reaches it.
      host.send(openLine('v-other-tenant', 's-x', 'native-live', 't2'));
      host.send(openLine('v-undeclared', 's-x', 'native-live', 't1', 'ci-status:nope'));
      host.send(openLine('v-sideways', 's-x', 'sideways'));
      await until(
        () => (host.stderr().match(/not a viewer's open; dropped/g) ?? []).length >= 3,
        'the three dropped opens',
      );

      // B closes; the plugin then addresses everyone it was ever told of:
      // only A's content is relayed.
      host.send(closeLine(VIEWER_B));
      host.send(actionLine('address-everyone-seen'));
      await until(
        () => addressed(host.upserts).some(u => u.text.startsWith('CI again')),
        "A's renewed content",
      );
      await until(
        () => host.stderr().includes('for a viewer that has not opened it'),
        "B's content dropped",
      );
      const again = addressed(host.upserts).filter(u => u.text.startsWith('CI again'));
      expect(again).toEqual([{ viewer: VIEWER_A, text: `CI again ${VIEWER_A}` }]);
      // Vacuity guard: the fixture did address B (the drop is logged above),
      // and no viewer other than A and B ever received content.
      expect(new Set(addressed(host.upserts).map(u => u.viewer))).toEqual(
        new Set([VIEWER_A, VIEWER_B]),
      );
    } finally {
      host.child.kill('SIGTERM');
    }
  });
});
