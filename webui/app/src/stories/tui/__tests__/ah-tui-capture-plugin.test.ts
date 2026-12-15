/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ15 (specs/WebUI-Testing-Architecture.md): the TUI captures are made
 * once and served from a cache keyed by the recording, the capture tool, the
 * key script, the card style, the theme and the `ah` binary. A second resolution runs nothing;
 * editing the key script, naming another theme or rebuilding `ah` captures
 * again; a capture whose steps are not the script's is refused.
 *
 * Mock justification: the recordings are a stand-in `RecordingCache` and the
 * capture tool a fake spawn, because the real ones replay a session in the
 * real `ah` viewer (cargo and a PTY, on a build host); what is under test is
 * the cache around them. The real tool runs in `just capture-tui-stories`.
 */

import { EventEmitter } from 'node:events';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { RecordingCache } from '../../../../vite/ah-recording-plugin';
import {
  createTuiCaptureCache,
  type TuiCaptureCacheOptions,
} from '../../../../vite/ah-tui-capture-plugin';

const SCRIPTS = 'webui/app/src/stories/tui/scripts';

/** The `demo` scenario's capture in `theme` (bands unless `style` says), default script. */
const ref = (theme: string) => ({
  scenario: 'demo',
  theme,
  script: 'default',
});

let root: string;
let ahPath: string;
let recordingDir: string;
const ensure = vi.fn();

function script(steps: string[]) {
  writeFileSync(
    join(root, SCRIPTS, 'default.json'),
    JSON.stringify({ steps: steps.map(name => ({ name, keys: [], expect: '.' })) }),
  );
}

beforeEach(() => {
  root = mkdtempSync(join(process.env['TMPDIR'] ?? tmpdir(), 'ah-tui-capture-test-'));
  mkdirSync(join(root, 'scripts'));
  writeFileSync(join(root, 'scripts/capture-tui-stories.sh'), '# capture v1\n');
  mkdirSync(join(root, 'tests/e2e-tests/acp-client-runs-scenario/tests'), { recursive: true });
  mkdirSync(join(root, 'tests/e2e-tests/acp-client-runs-scenario/src'), { recursive: true });
  writeFileSync(
    join(root, 'tests/e2e-tests/acp-client-runs-scenario/tests/tui_capture.rs'),
    '//\n',
  );
  writeFileSync(
    join(root, 'tests/e2e-tests/acp-client-runs-scenario/src/native_tui_harness.rs'),
    '//\n',
  );
  mkdirSync(join(root, SCRIPTS), { recursive: true });
  script(['rest', 'open-one']);
  ahPath = join(root, 'ah');
  writeFileSync(ahPath, '#!/bin/sh\n');
  chmodSync(ahPath, 0o755);
  recordingDir = join(root, 'recording');
  mkdirSync(recordingDir);
  writeFileSync(join(recordingDir, 'session.ahr'), 'AHR');
  ensure.mockReset();
  ensure.mockResolvedValue(recordingDir);
});

afterEach(() => {
  rmSync(root, { recursive: true, force: true });
});

const recordings = (): RecordingCache => ({
  scenarios: () => [{ name: 'demo', agent: 'codex', scenario: 'demo.yaml' }],
  key: () => 'demo-0123',
  isRecorded: () => true,
  ensure,
  bundle: () => Promise.reject(new Error('not used')),
  inputs: () => [],
  tool: () => ({ path: ahPath, version: 'ah 1.0' }),
});

/** The capture tool stand-in: writes a capture of `steps` to --out, then exits `code`. */
function fakeCapture(steps?: string[], code = 0) {
  return vi.fn((_command: string, args: readonly string[]) => {
    const child = new EventEmitter();
    const out = args[args.indexOf('--out') + 1]!;
    const names = steps ?? ['rest', 'open-one'];
    setTimeout(() => {
      writeFileSync(
        out,
        JSON.stringify({
          theme: args[args.indexOf('--theme') + 1],
          ui: 'activity',
          cols: 120,
          rows: 36,
          ah: 'ah 1.0',
          steps: names.map(name => ({ name, keys: [], ansi: `\u001b[1m${name}`, text: name })),
        }),
      );
      child.emit('close', code);
    }, 5);
    return child as unknown as ReturnType<NonNullable<TuiCaptureCacheOptions['spawnCapture']>>;
  });
}

function cache(
  spawnCapture: ReturnType<typeof fakeCapture>,
  replayHelp = () => 'Usage: ah agent replay [OPTIONS]\n      --ui <UI>  activity or native\n',
) {
  return createTuiCaptureCache({
    repoRoot: root,
    recordings: recordings(),
    spawnCapture: spawnCapture as unknown as NonNullable<TuiCaptureCacheOptions['spawnCapture']>,
    replayHelp,
  });
}

describe('ah-tui-capture cache (WTA-AREQ15)', () => {
  it('captures once: a second resolution, in a new process too, runs nothing', async () => {
    const spawn = fakeCapture();
    const capture = await cache(spawn).capture(ref('solarized-dark'));
    expect(capture.steps.map(step => step.name)).toEqual(['rest', 'open-one']);
    expect(capture.theme).toBe('solarized-dark');
    const args = spawn.mock.calls[0]![1];
    expect(args).toEqual(
      expect.arrayContaining([
        '--ahr',
        join(recordingDir, 'session.ahr'),
        '--theme',
        'solarized-dark',
      ]),
    );
    // One style (AAT-AREQ3 retired): the capture names none.
    expect(args).not.toContain('--card-style');

    const again = fakeCapture();
    await cache(again).capture(ref('solarized-dark'));
    expect(again).not.toHaveBeenCalled();
  });

  it('an ah without `agent replay --ui` fails early, by name, and captures nothing', async () => {
    const spawn = fakeCapture();
    const old = cache(spawn, () => 'Usage: ah agent replay [OPTIONS]\n      --theme <THEME>\n');
    await expect(old.capture(ref('solarized-dark'))).rejects.toThrow(
      /ah 1\.0\) has no `ah agent replay --ui`.*set AH/,
    );
    expect(spawn).not.toHaveBeenCalled();
  });

  it('the theme, the key script and a rebuilt ah each change the key', () => {
    const captures = cache(fakeCapture());
    const base = captures.key(ref('catppuccin-mocha'));
    expect(captures.key(ref('terminal-dark'))).not.toBe(base);

    script(['rest', 'open-one', 'full']);
    const edited = captures.key(ref('catppuccin-mocha'));
    expect(edited).not.toBe(base);

    // Same path and version line, rebuilt: a new modification time.
    utimesSync(ahPath, new Date(2030, 0, 1), new Date(2030, 0, 1));
    expect(captures.key(ref('catppuccin-mocha'))).not.toBe(edited);
  });

  it('refuses a capture whose steps are not the script’s, and caches nothing', async () => {
    const wrong = fakeCapture(['rest']);
    await expect(cache(wrong).capture(ref('high-contrast'))).rejects.toThrow(
      /its steps \(rest\) are not the script's \(rest, open-one\)/,
    );
    const right = fakeCapture();
    await cache(right).capture(ref('high-contrast'));
    expect(right).toHaveBeenCalledTimes(1);
  });

  it('a failed capture names the recipe and its log', async () => {
    await expect(cache(fakeCapture(undefined, 3)).capture(ref('terminal-light'))).rejects.toThrow(
      /`just capture-tui-stories` exited 3; its log is /,
    );
  });

  it('an unknown theme or card style and a recording without its .ahr are errors, not data', async () => {
    const captures = cache(fakeCapture());
    expect(() => captures.key(ref('neon'))).toThrow(/unknown TUI theme neon/);
    rmSync(join(recordingDir, 'session.ahr'));
    await expect(captures.capture(ref('solarized-light'))).rejects.toThrow(/has no session\.ahr/);
  });

  it('the capture tool missing from the checkout names the recipe', () => {
    rmSync(join(root, 'scripts/capture-tui-stories.sh'));
    expect(() => cache(fakeCapture()).key(ref('solarized-dark'))).toThrow(
      /scripts\/capture-tui-stories\.sh is not in this checkout.*just capture-tui-stories/,
    );
  });

  it('lists the key scripts in the checkout', () => {
    writeFileSync(join(root, SCRIPTS, 'scroll.json'), '{"steps":[{"name":"a"}]}');
    expect(cache(fakeCapture()).scripts()).toEqual(['default', 'scroll']);
  });
});
