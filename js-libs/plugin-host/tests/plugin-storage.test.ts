// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * CFM-M1 "plugin storage directory per tenant and plugin"
 * (milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org;
 * specs/Plugin-Framework.md PF-AREQ7, § Plugin storage).
 *
 * Real worker threads in a real `LiveServiceHost` over `fixtures/plugins-store`
 * and a temporary state root; the probe writes a file through the path it was
 * given and the test reads it from where the spec says it is.
 */

import {
  appendFileSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join, relative } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  STATE_DIR_ENV,
  pathSegment,
  resolveStateRoot,
  storageDirPath,
} from '../src/plugin-storage.js';
import { NOGRANT, OTHER, PROBE, SHARED, storeHost } from './store-probe-helpers.js';

vi.setConfig({ testTimeout: 60_000 });

let logPath = '';
let failed = false;
const cleanups: (() => void | Promise<void>)[] = [];

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-storage-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  writeFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(async () => {
  for (const c of cleanups.splice(0).reverse()) await c();
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

function tempRoot(): string {
  const dir = mkdtempSync(join(tmpdir(), 'ah-storage-'));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

describe('the state root and the layout', () => {
  it('resolves AH_PLUGIN_HOST_STATE_DIR, then XDG_STATE_HOME, then the home directory', () => {
    const home = () => '/home/u';
    expect(resolveStateRoot({ [STATE_DIR_ENV]: '/srv/ah', XDG_STATE_HOME: '/x' }, home)).toBe(
      '/srv/ah',
    );
    // A relative path is refused rather than resolved against a working directory.
    expect(resolveStateRoot({ [STATE_DIR_ENV]: 'rel/dir' }, home)).toBeNull();
    expect(resolveStateRoot({ XDG_STATE_HOME: '/x' }, home)).toBe('/x/agent-harbor/plugin-host');
    // The XDG spec ignores a relative XDG_STATE_HOME.
    expect(resolveStateRoot({ XDG_STATE_HOME: 'x' }, home)).toBe(
      '/home/u/.local/state/agent-harbor/plugin-host',
    );
    expect(resolveStateRoot({}, () => '')).toBeNull();
  });

  it('encodes every id as one segment that cannot climb or split', () => {
    for (const id of ['..', '.', '', 'a/b', 'a\\b', 'x.y', "it's", '%2E']) {
      const seg = pathSegment(id);
      expect(seg, id).not.toMatch(/[./\\]/);
      expect(seg.length, id).toBeGreaterThan(0);
    }
    // Injective on the cases that matter: distinct ids, distinct segments.
    const ids = ['..', '%2E%2E', '.', '', '%00', 'a.b', 'a%2Eb'];
    expect(new Set(ids.map(pathSegment)).size).toBe(ids.length);
    const root = '/r';
    expect(relative(root, storageDirPath(root, '..', '../..'))).toBe(
      'tenants/%2E%2E/plugins/%2E%2E%2F%2E%2E/storage',
    );
  });
});

describe('ctx.storage.dir in live workers', () => {
  it('a granted worker gets an existing 0700 directory per tenant, stable across calls and hosts', async () => {
    const root = tempRoot();
    const { host, start, call } = storeHost(root, { log });
    cleanups.push(() => host.shutdown());
    await start(PROBE, 'store-probe', 'org-a');
    await start(PROBE, 'store-probe', 'org-b');
    await start(OTHER, 'store-other', 'org-a');

    const a = await call('store-probe', 'org-a', { op: 'write', name: 'note.txt', text: 'from a' });
    const b = await call('store-probe', 'org-b', { op: 'write', name: 'note.txt', text: 'from b' });
    const expectedA = storageDirPath(root, 'org-a', 'store-probe');
    expect(a.result).toBe(join(expectedA, 'note.txt'));
    // The vacuity guard: the file is where the spec puts it, with what was written.
    expect(readFileSync(join(expectedA, 'note.txt'), 'utf8')).toBe('from a');
    expect(statSync(expectedA).mode & 0o777).toBe(0o700);
    // The negative control: the other tenant's directory differs and holds its own file only.
    const expectedB = storageDirPath(root, 'org-b', 'store-probe');
    expect(b.result).toBe(join(expectedB, 'note.txt'));
    expect(readFileSync(join(expectedB, 'note.txt'), 'utf8')).toBe('from b');
    // Another plugin of the same tenant gets its own, empty, directory.
    const other = await call('store-other', 'org-a', { op: 'dir' });
    expect(other.result).toBe(storageDirPath(root, 'org-a', 'store-other'));
    expect(existsSync(join(String(other.result), 'note.txt'))).toBe(false);
    // The same answer on a second call, and from a new host over the same root.
    expect((await call('store-probe', 'org-a', { op: 'dir' })).result).toBe(expectedA);
    await host.shutdown();
    const again = storeHost(root, { log });
    cleanups.push(() => again.host.shutdown());
    await again.start(PROBE, 'store-probe', 'org-a');
    expect((await again.call('store-probe', 'org-a', { op: 'dir' })).result).toBe(expectedA);
  });

  it('refuses an undeclared plugin, the shared tier, and a host with no state root', async () => {
    const root = tempRoot();
    const { host, start, call } = storeHost(root, { log });
    cleanups.push(() => host.shutdown());
    await start(NOGRANT, 'store-nogrant', 'org-a');
    await start(SHARED, 'store-shared');
    const nogrant = await call('store-nogrant', 'org-a', { op: 'dir' });
    expect(nogrant.error).toBe('not-granted');
    expect(nogrant.message).toContain('"storage": ["dir"]');
    expect((await call('store-shared', undefined, { op: 'dir' })).error).toBe('shared-tier');
    // Nothing was created for the refused plugins.
    expect(existsSync(storageDirPath(root, 'org-a', 'store-nogrant'))).toBe(false);

    const bare = storeHost(null, { log });
    cleanups.push(() => bare.host.shutdown());
    await bare.start(PROBE, 'store-probe', 'org-a');
    expect((await bare.call('store-probe', 'org-a', { op: 'dir' })).error).toBe('unavailable');
  });
});
