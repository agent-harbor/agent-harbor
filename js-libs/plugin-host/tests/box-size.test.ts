// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The host's half of the real TUI box (PMON-M2 framework change (3), PF-AREQ3,
 * specs/Plugin-Framework.md § Box size): the host keeps the last box per tenant
 * and contribution, delivers each `contribution/resize` to the plugin's worker
 * as a `resize` contribution event with `value: { w, h }`, and a box that
 * arrives while the workers start (the server replays the kept boxes right
 * after `hello`) reaches the worker once it has activated. The promotion
 * monitor lays its TUI frame out for the box it was told.
 *
 * The `serve.ts` cases run the real host process with the `box-probe` fixture,
 * whose TUI frame names the box it renders for. The server's half is
 * `crates/ah-rest-server/tests/plugin_box_replay.rs`, the dashboard's
 * `crates/ah-tui/tests/tui_dashboard_pty_plugin_box_size.rs`.
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { appendFileSync, existsSync, readFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  BoxMemory,
  MAX_KEPT_BOXES,
  parseBox,
  pluginOfContribution,
  resizeEvent,
} from '../src/box-memory.js';
import { validateMessage } from '../src/protocol.js';
import { fixturePluginsDir } from './helpers.js';
import {
  activate,
  boxOfResize,
  MIN_SIZE_TUI_BOX,
  PANEL_MIN_SIZE,
} from '../plugins/promotion-monitor/index.mjs';
import { panelState, reduceEvent } from '../plugins/promotion-monitor/panel-state.mjs';
import { renderTui } from '../plugins/promotion-monitor/render-tui.mjs';

// A child process with real worker threads on a loaded host.
vi.setConfig({ testTimeout: 120_000 });

const PROBE_DIR = fixturePluginsDir('plugins-box-size');
const PROBE = 'box-probe:box';

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-box-size-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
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

// ---- the kept boxes -----------------------------------------------------------

describe('the boxes the host keeps', () => {
  it('reads only a positive whole box no larger than the core allows', () => {
    expect(parseBox({ w: 118, h: 6 })).toEqual({ w: 118, h: 6 });
    expect(parseBox({ w: 65535, h: 1 })).toEqual({ w: 65535, h: 1 });
    for (const bad of [
      undefined,
      null,
      [118, 6],
      { w: 118 },
      { w: 0, h: 6 },
      { w: 118, h: -1 },
      { w: 1.5, h: 6 },
      { w: '118', h: 6 },
      { w: 65536, h: 6 },
    ]) {
      expect(parseBox(bad), JSON.stringify(bad)).toBeUndefined();
    }
  });

  it('keeps the last box per tenant and contribution and gives each worker its own', () => {
    const boxes = new BoxMemory();
    const kept = (tenant: string | undefined, contributionId: string, w: number, h: number) => ({
      tenant,
      contributionId,
      surface: 'tui' as const,
      box: { w, h },
    });
    expect(boxes.record(kept('a', 'p:panel', 118, 6))).toBe(true);
    expect(boxes.record(kept('b', 'p:panel', 60, 6))).toBe(true);
    // A second viewer of tenant a: the last report wins.
    expect(boxes.record(kept('a', 'p:panel', 78, 6))).toBe(true);
    expect(boxes.record(kept('a', 'p:panel', 78, 6))).toBe(false);
    expect(boxes.record(kept(undefined, 'p:other', 40, 3))).toBe(true);
    expect(boxes.record(kept('a', 'q:panel', 30, 4))).toBe(true);

    expect(boxes.forWorker('p', 'a')).toEqual([
      kept('a', 'p:panel', 78, 6),
      kept(undefined, 'p:other', 40, 3),
    ]);
    expect(boxes.forWorker('p', 'b')).toEqual([
      kept('b', 'p:panel', 60, 6),
      kept(undefined, 'p:other', 40, 3),
    ]);
    expect(boxes.forWorker('p', undefined)).toEqual([kept(undefined, 'p:other', 40, 3)]);
    expect(boxes.forWorker('q', 'b')).toEqual([]);
    expect(pluginOfContribution('p:panel')).toBe('p');
    expect(resizeEvent(kept('a', 'p:panel', 78, 6))).toEqual({
      contributionId: 'p:panel',
      surface: 'tui',
      type: 'resize',
      value: { w: 78, h: 6 },
    });
  });
});

describe('the kept boxes are bounded', () => {
  it('evicts the least recently reported box beyond the limit', () => {
    const boxes = new BoxMemory(3);
    const kept = (tenant: string, contributionId: string, w: number) => ({
      tenant,
      contributionId,
      surface: 'tui' as const,
      box: { w, h: 6 },
    });
    boxes.record(kept('a', 'p:panel', 118));
    boxes.record(kept('b', 'p:panel', 60));
    boxes.record(kept('x', 'p:junk-0', 10));
    // a re-reported: now the most recent, so b is the one evicted next.
    boxes.record(kept('a', 'p:panel', 78));
    boxes.record(kept('x', 'p:junk-1', 10));
    expect(boxes.size).toBe(3);
    expect(boxes.forWorker('p', 'a')).toEqual([kept('a', 'p:panel', 78)]);
    expect(boxes.forWorker('p', 'b')).toEqual([]);
    for (let i = 2; i < 100; i++) boxes.record(kept('x', `p:junk-${i}`, 10));
    expect(boxes.size).toBe(3);
    expect(new BoxMemory().size).toBe(0);
    expect(MAX_KEPT_BOXES).toBe(1024);
  });
});

// ---- serve.ts -------------------------------------------------------------------

/** The real host process over the box-probe fixture, and the probe's TUI frames. */
function serveProbe(): {
  child: ChildProcessWithoutNullStreams;
  frames: string[];
  stderr: () => string;
  ready: Promise<void>;
  send: (msg: unknown) => void;
} {
  const repo = fileURLToPath(new URL('../../../', import.meta.url));
  const tsx = join(repo, 'node_modules/.bin/tsx');
  expect(existsSync(tsx), `the repository's tsx (${tsx}); run yarn install`).toBe(true);
  const child = spawn(tsx, [fileURLToPath(new URL('../src/serve.ts', import.meta.url))], {
    env: { ...process.env, AH_PLUGIN_HOST_PLUGINS_DIR: PROBE_DIR },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  let stderr = '';
  child.stderr.on('data', (d: Buffer) => {
    stderr += d.toString();
    log(`stderr: ${d.toString().trimEnd()}`);
  });
  const frames: string[] = [];
  const ready = new Promise<void>((resolve, reject) => {
    child.on('exit', code => reject(new Error(`serve.ts exited with ${code} before ready`)));
    createInterface({ input: child.stdout }).on('line', line => {
      log(`stdout: ${line}`);
      const msg = JSON.parse(line) as { method: string; params: Record<string, unknown> };
      if (msg.method === 'panel/tui/frame' && msg.params['contributionId'] === PROBE) {
        frames.push(String(msg.params['ansi']));
      } else if (msg.method === 'ready') {
        resolve();
      }
    });
  });
  const send = (msg: unknown) => {
    log(`stdin: ${JSON.stringify(msg)}`);
    child.stdin.write(`${JSON.stringify(msg)}\n`);
  };
  return { child, frames, stderr: () => stderr, ready, send };
}

/** The `contribution/resize` line the supervisor writes for a box. */
function resizeLine(w: unknown, h: unknown, tenant: string | null = 't1') {
  return {
    method: 'contribution/resize',
    tenant,
    params: { contributionId: PROBE, surface: 'tui', box: { w, h } },
  };
}

async function until(pred: () => boolean, what: string): Promise<void> {
  const deadline = Date.now() + 60_000;
  while (!pred()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await new Promise(r => setTimeout(r, 20));
  }
}

describe('serve.ts delivers the TUI box to the plugin', () => {
  it('a box sent before the worker activated reaches it right after activate', async () => {
    const probe = serveProbe();
    try {
      // As the supervisor replays the kept box right after `hello`: written
      // at once, before the worker has started.
      const replay = resizeLine(118, 6);
      expect(validateMessage({ method: replay.method, params: replay.params }).valid).toBe(true);
      probe.send(replay);
      await probe.ready;
      await until(() => probe.frames.length >= 2, 'the frame for the replayed box');
      // The activate frame is for its minSize; the next is for the box.
      expect(probe.frames[0]).toMatch(/^box 40x3 minSize gen \w+ frame 1$/);
      expect(probe.frames[1]).toMatch(/^box 118x6 told gen \w+ frame 2$/);

      // A live box after ready, then one that is not a box.
      probe.send(resizeLine(78, 6));
      await until(() => probe.frames.length >= 3, 'the frame for the live box');
      expect(probe.frames[2]).toMatch(/^box 78x6 told gen \w+ frame 3$/);
      probe.send(resizeLine(0, 6));
      probe.send(resizeLine('wide', 6));
      await until(
        () => /not a box; dropped[\s\S]*not a box; dropped/.test(probe.stderr()),
        'the drops',
      );
      // An untagged box (the single-tenant default) reaches the worker too.
      probe.send(resizeLine(50, 6, null));
      await until(() => probe.frames.length >= 4, 'the untagged box');
      expect(probe.frames[3]).toMatch(/^box 50x6 told gen \w+ frame 4$/);
      expect(probe.frames).toHaveLength(4);
    } finally {
      probe.child.kill('SIGTERM');
    }
  });

  it('without a box the plugin renders for its minSize only', async () => {
    const probe = serveProbe();
    try {
      await probe.ready;
      await until(() => probe.frames.length >= 1, 'the activate frame');
      await new Promise(r => setTimeout(r, 300));
      expect(probe.frames).toHaveLength(1);
      expect(probe.frames[0]).toMatch(/^box 40x3 minSize gen \w+ frame 1$/);
    } finally {
      probe.child.kill('SIGTERM');
    }
  });
});

// ---- the promotion monitor ---------------------------------------------------------

describe('the promotion monitor renders its TUI frame for the reported box', () => {
  it('falls back to the minSize its manifest declares', () => {
    const manifest = JSON.parse(
      readFileSync(
        fileURLToPath(new URL('../plugins/promotion-monitor/ah-plugin.json', import.meta.url)),
        'utf8',
      ),
    ) as { contributes: { panels: { id: string; minSize: { w: number; h: number } }[] } };
    const panel = manifest.contributes.panels.find(p => p.id === 'promotions');
    expect(panel?.minSize).toEqual({ ...PANEL_MIN_SIZE });
    expect(MIN_SIZE_TUI_BOX).toEqual({ cols: panel!.minSize.w, rows: panel!.minSize.h });
  });

  it('lays out for its minSize before any box, not for a guessed 78 x 6', async () => {
    const tui: string[] = [];
    const ctx = {
      registerPanel: () => 'promotion-monitor:promotions',
      pushWebFrame: () => {},
      pushTuiFrame: (_id: string, ansi: string) => tui.push(ansi),
      onEvent: () => {},
      onOptionsChanged: () => {},
      secret: () => 'test-token',
      options: { repos: ['metacraft-labs/a', 'metacraft-labs/b', 'metacraft-labs/c'] },
    };
    // Three repositories whose reads all fail: a refreshed state whose title
    // line ("Promotions  3 repos · refreshed ...") is wider than 40 columns.
    const reader = {
      fetchRepos: async (repos: string[]) =>
        new Map(repos.map(r => [r, { facts: {}, errors: ['unreachable'] }])),
    };
    await activate(ctx, { reader, setTimer: () => 1, clearTimer: () => {}, now: () => 0 });
    await until(() => tui.length >= 2, 'the refreshed frame');
    // eslint-disable-next-line no-control-regex
    const visible = (line: string) => [...line.replace(/\u001b\[[0-9;]*m/g, '')].length;
    for (const frame of tui) {
      const lines = frame.split('\r\n');
      expect(lines.length, frame).toBeLessThanOrEqual(PANEL_MIN_SIZE.h);
      for (const line of lines) expect(visible(line), line).toBeLessThanOrEqual(PANEL_MIN_SIZE.w);
    }
    // Vacuity guard: the refreshed title took its 40-column form, which keeps
    // the refresh time ("00:00 UTC") but drops the date; a 78-column layout
    // prints "Promotions  3 repos · refreshed 1970-01-01 00:00 UTC" (52
    // columns), which would not have passed the bound above. (Before PMON-M2's
    // narrow title the line was cut at exactly 40 columns, losing the time.)
    const title = tui[1]!.split('\r\n')[0]!;
    // eslint-disable-next-line no-control-regex
    const titleText = title.replace(/\u001b\[[0-9;]*m/g, '');
    expect(titleText).toContain('00:00 UTC');
    expect(titleText).not.toContain('1970-01-01');
    expect(
      visible(
        renderTui(panelState({ rows: [], refreshedAt: '1970-01-01T00:00:00.000Z' }), {
          cols: 78,
          rows: 6,
        }).split('\r\n')[0]!,
      ),
    ).toBeGreaterThan(PANEL_MIN_SIZE.w);
  });

  it('reads a resize event as a box and ignores anything else', () => {
    expect(boxOfResize({ type: 'resize', value: { w: 118, h: 6 } })).toEqual({
      cols: 118,
      rows: 6,
    });
    expect(boxOfResize({ type: 'resize', value: { w: 0, h: 6 } })).toBeNull();
    expect(boxOfResize({ type: 'resize', value: { w: 50 } })).toBeNull();
    expect(boxOfResize({ type: 'resize' })).toBeNull();
    expect(
      boxOfResize({ type: 'action', name: 'filter:pr-red', value: { w: 1, h: 1 } }),
    ).toBeNull();
    expect(boxOfResize(undefined)).toBeNull();
  });

  it('pushes a TUI frame for each new box and keeps it for later frames', async () => {
    const web: string[] = [];
    const tui: string[] = [];
    let handler: ((e: unknown) => void) | undefined;
    const ctx = {
      registerPanel: () => 'promotion-monitor:promotions',
      pushWebFrame: (_id: string, html: string) => web.push(html),
      pushTuiFrame: (_id: string, ansi: string) => tui.push(ansi),
      onEvent: (h: (e: unknown) => void) => {
        handler = h;
      },
      secret: () => undefined,
      options: {},
    };
    await activate(ctx);
    const unconfigured = panelState({ message: 'No repositories configured.' });
    // Before any box: the panel's minSize (40 x 3), not a guessed 78 x 6.
    expect(MIN_SIZE_TUI_BOX).toEqual({ cols: 40, rows: 3 });
    expect(tui).toEqual([renderTui(unconfigured, { cols: 40, rows: 3 })]);
    expect(web).toHaveLength(1);

    // A narrow box (counts only, below 60 columns), then the 120-column band.
    handler!({
      contributionId: 'promotion-monitor:promotions',
      surface: 'tui',
      type: 'resize',
      value: { w: 30, h: 6 },
    });
    expect(tui[1]).toBe(renderTui(unconfigured, { cols: 30, rows: 6 }));
    handler!({
      contributionId: 'promotion-monitor:promotions',
      surface: 'tui',
      type: 'resize',
      value: { w: 118, h: 6 },
    });
    expect(tui[2]).toBe(renderTui(unconfigured, { cols: 118, rows: 6 }));
    expect(tui[1]).not.toBe(tui[2]);
    // The web frame does not depend on the box: not pushed again.
    expect(web).toHaveLength(1);
    // Not a box: nothing.
    handler!({ type: 'resize', value: { w: -1, h: 6 } });
    expect(tui).toHaveLength(3);

    // A later state change is laid out for the box last told.
    const filter = { type: 'action', name: 'filter:pr-red', surface: 'web' };
    handler!(filter);
    expect(tui).toHaveLength(4);
    expect(tui[3]).toBe(renderTui(reduceEvent(unconfigured, filter)!, { cols: 118, rows: 6 }));
    expect(web).toHaveLength(2);
  });
});
