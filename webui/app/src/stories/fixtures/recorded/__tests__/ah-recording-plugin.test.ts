/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ13, amendment of 2026-11-19 (specs/WebUI-Testing-Architecture.md):
 * the recordings are not committed; the `ah-recording` plugin records a
 * scenario once and serves it from a cache keyed by the scenario, the exporter,
 * the recorder and the tools' versions. A second resolution runs nothing, an
 * edited scenario records again, and a missing tool names the recipe.
 */

import { EventEmitter } from 'node:events';
import { chmodSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  MissingToolError,
  RECORDING_FILES,
  ahRecordingPlugin,
  createRecordingCache,
  type RecordingCacheOptions,
} from '../../../../../vite/ah-recording-plugin';
import { recordScenarios } from '../../../../../vite/ah-recording-global-setup';

const DRIVER_DIR = 'tests/e2e-tests/acp-client-runs-scenario/tests';
const SCENARIO = 'tests/scenarios/webui-state/demo.yaml';

let root: string;
let bin: string;

function tool(name: string) {
  const path = join(bin, name);
  writeFileSync(path, '#!/bin/sh\n');
  chmodSync(path, 0o755);
}

beforeEach(() => {
  root = mkdtempSync(join(process.env['TMPDIR'] ?? tmpdir(), 'ah-recording-test-'));
  bin = join(root, 'bin');
  mkdirSync(bin);
  mkdirSync(join(root, 'scripts'));
  mkdirSync(join(root, 'tests/scenarios/webui-state'), { recursive: true });
  writeFileSync(join(root, 'scripts/record-webui-fixtures.sh'), '# recorder v1\n');
  writeFileSync(join(root, 'scripts/ahr-to-webui-fixtures.py'), '# exporter v1\n');
  mkdirSync(join(root, DRIVER_DIR), { recursive: true });
  writeFileSync(join(root, DRIVER_DIR, 'webui_recording.rs'), '// driver v1\n');
  writeFileSync(join(root, SCENARIO), 'name: demo\n');
  for (const name of ['ah', 'codex', 'cargo', 'curl', 'git', 'python3']) tool(name);
});

afterEach(() => {
  rmSync(root, { recursive: true, force: true });
});

/** The recorder stand-in: writes a recording into WEBUI_RECORDING_OUT, then exits 0. */
function fakeSpawn(delayMs = 5) {
  return vi.fn(
    (_command: string, args: readonly string[], options: { env?: NodeJS.ProcessEnv }) => {
      const child = new EventEmitter();
      const out = options.env?.['WEBUI_RECORDING_OUT'];
      setTimeout(() => {
        if (out) {
          for (const file of Object.values(RECORDING_FILES)) {
            writeFileSync(
              join(out, file),
              JSON.stringify(file === 'meta.json' ? { name: args[0] } : []),
            );
          }
        }
        child.emit('close', 0);
      }, delayMs);
      return child as unknown as ReturnType<NonNullable<RecordingCacheOptions['spawn']>>;
    },
  );
}

function cache(spawn: ReturnType<typeof fakeSpawn>, path = bin) {
  const exec = vi.fn((command: string, args: readonly string[]) =>
    args[0] === '--list' ? `demo\tcodex\t${SCENARIO}\n` : `${command.split('/').pop()} 1.0\n`,
  );
  return {
    exec,
    cache: createRecordingCache({
      repoRoot: root,
      env: { PATH: path },
      exec,
      spawn: spawn as unknown as NonNullable<RecordingCacheOptions['spawn']>,
    }),
  };
}

describe('wta_areq13 the ah-recording cache', () => {
  it('records a scenario once: the second resolution runs nothing', async () => {
    const spawn = fakeSpawn();
    const { cache: first } = cache(spawn);
    expect(first.isRecorded('demo')).toBe(false);
    const bundle = await first.bundle('demo');
    expect(spawn).toHaveBeenCalledTimes(1);
    expect(spawn.mock.calls[0]![0]).toBe(join(root, 'scripts/record-webui-fixtures.sh'));
    expect(spawn.mock.calls[0]![1]).toEqual(['demo']);
    expect(bundle.meta).toEqual({ name: 'demo' });
    expect(Object.keys(bundle).sort()).toEqual(Object.keys(RECORDING_FILES).sort());

    // Again in the same process, and in another (a fresh cache over the same directory).
    await first.bundle('demo');
    const { cache: second } = cache(spawn);
    expect(second.isRecorded('demo')).toBe(true);
    await second.bundle('demo');
    expect(spawn).toHaveBeenCalledTimes(1);
    // The recording is under target/webui-recordings/<key>/.
    expect(await second.ensure('demo')).toBe(
      join(root, 'target/webui-recordings', second.key('demo')),
    );
  });

  it('parallel workers record once (the lock)', async () => {
    const spawn = fakeSpawn(200);
    const workers = [cache(spawn).cache, cache(spawn).cache, cache(spawn).cache];
    const dirs = await Promise.all(workers.map(worker => worker.ensure('demo')));
    expect(new Set(dirs).size).toBe(1);
    expect(spawn).toHaveBeenCalledTimes(1);
  });

  it('editing the scenario, the exporter, the recorder or its driver changes the key', async () => {
    const spawn = fakeSpawn();
    const { cache: recordings } = cache(spawn);
    const keys = [recordings.key('demo')];
    expect(keys[0]).toMatch(/^demo-[0-9a-f]{20}$/);
    writeFileSync(join(root, SCENARIO), 'name: demo\n# one more step\n');
    keys.push(recordings.key('demo'));
    writeFileSync(join(root, 'scripts/ahr-to-webui-fixtures.py'), '# exporter v2\n');
    keys.push(recordings.key('demo'));
    writeFileSync(join(root, 'scripts/record-webui-fixtures.sh'), '# recorder v2\n');
    keys.push(recordings.key('demo'));
    // The interactive driver (the native-TUI runner's webui_recording test).
    writeFileSync(join(root, DRIVER_DIR, 'webui_recording.rs'), '// driver v2\n');
    keys.push(recordings.key('demo'));
    expect(new Set(keys).size).toBe(5);
    // The edited scenario is recorded again.
    await recordings.ensure('demo');
    expect(spawn).toHaveBeenCalledTimes(1);
    writeFileSync(join(root, SCENARIO), 'name: demo\n# edited again\n');
    await recordings.ensure('demo');
    expect(spawn).toHaveBeenCalledTimes(2);
  });

  it('the versions of ah and of the agent CLI are in the key', () => {
    const spawn = fakeSpawn();
    const a = cache(spawn);
    const b = createRecordingCache({
      repoRoot: root,
      env: { PATH: bin },
      exec: (command, args) =>
        args[0] === '--list'
          ? `demo\tcodex\t${SCENARIO}\n`
          : command.endsWith('/codex')
            ? 'codex-cli 2.0\n'
            : 'x 1.0\n',
      spawn: spawn as unknown as NonNullable<RecordingCacheOptions['spawn']>,
    });
    expect(a.cache.key('demo')).not.toBe(b.key('demo'));
  });

  it('a missing tool fails with the recipe and the tool, and records nothing', async () => {
    rmSync(join(bin, 'codex'));
    const spawn = fakeSpawn();
    const { cache: recordings } = cache(spawn);
    await expect(recordings.ensure('demo')).rejects.toThrow(
      /`codex` is not on PATH.*just record-webui-fixtures demo/,
    );
    expect(spawn).not.toHaveBeenCalled();
    expect(recordings.isRecorded('demo')).toBe(false);
  });

  it('a recording that fails halfway is not cached, and the next resolution records again', async () => {
    // The recorder writes part of a recording, then fails.
    const failing = vi.fn(
      (_command: string, _args: readonly string[], options: { env?: NodeJS.ProcessEnv }) => {
        const child = new EventEmitter();
        const out = options.env?.['WEBUI_RECORDING_OUT'];
        setTimeout(() => {
          if (out) writeFileSync(join(out, RECORDING_FILES.meta), '{}');
          child.emit('close', 1);
        }, 5);
        return child as unknown as ReturnType<NonNullable<RecordingCacheOptions['spawn']>>;
      },
    );
    const { cache: recordings } = cache(failing as unknown as ReturnType<typeof fakeSpawn>);
    await expect(recordings.ensure('demo')).rejects.toThrow(/exited 1/);
    expect(recordings.isRecorded('demo')).toBe(false);
    const cacheRoot = join(root, 'target/webui-recordings');
    expect(readdirSync(cacheRoot).filter(entry => !entry.endsWith('.log'))).toEqual([]);

    const spawn = fakeSpawn();
    const { cache: retry } = cache(spawn);
    await retry.ensure('demo');
    expect(spawn).toHaveBeenCalledTimes(1);
    expect(retry.isRecorded('demo')).toBe(true);
  });

  it('an unknown scenario names where recordable scenarios come from', async () => {
    const { cache: recordings } = cache(fakeSpawn());
    await expect(recordings.ensure('nope')).rejects.toThrow(/no recordable scenario/);
  });
});

describe('the ah-recording plugin', () => {
  it('resolves `ah-recording:` imports, and its index lists the scenarios with lazy loaders', async () => {
    const spawn = fakeSpawn();
    const plugin = ahRecordingPlugin({
      repoRoot: root,
      env: { PATH: bin },
      exec: (_command, args) => (args[0] === '--list' ? `demo\tcodex\t${SCENARIO}\n` : 'x 1.0\n'),
      spawn: spawn as unknown as NonNullable<RecordingCacheOptions['spawn']>,
    });
    expect(plugin.resolveId('ah-recording:demo')).toBe('\0ah-recording:demo');
    expect(plugin.resolveId('./other')).toBeNull();
    const watched: string[] = [];
    const context = { addWatchFile: (file: string) => watched.push(file) };
    const index = await plugin.load.call(context, '\0ah-recording:index');
    expect(index).toContain('"name":"demo"');
    expect(index).toContain('"recorded":false');
    expect(index).toContain(`import("ah-recording:demo")`);
    // Building the index records nothing.
    expect(spawn).not.toHaveBeenCalled();
    const module = await plugin.load.call(context, '\0ah-recording:demo');
    expect(module).toMatch(/^export default JSON\.parse\(/);
    expect(watched).toContain(join(root, SCENARIO));
    expect(spawn).toHaveBeenCalledTimes(1);
  });
});

describe("Vitest's global setup", () => {
  it('a scenario whose tool is missing is skipped, and the scenarios after it are recorded', async () => {
    const ensured: string[] = [];
    const recordings = {
      isRecorded: (name: string) => name === 'recorded',
      ensure: (name: string) => {
        if (name === 'no-codex')
          return Promise.reject(new MissingToolError('`codex` is not on PATH'));
        ensured.push(name);
        return Promise.resolve(name);
      },
    };
    await recordScenarios(recordings, ['no-codex', 'recorded', 'claude']);
    expect(ensured).toEqual(['claude']);
  });

  it('any other failure fails the run', async () => {
    const recordings = {
      isRecorded: () => false,
      ensure: () => Promise.reject(new Error('the recorder exited 1')),
    };
    await expect(recordScenarios(recordings, ['claude'])).rejects.toThrow(/exited 1/);
  });
});
