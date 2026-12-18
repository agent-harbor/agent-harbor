/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `ah-tui-capture`: the Vite plugin that serves captures of the TUI's own
 * views to Storybook and Vitest (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ15).
 *
 *   import capture from 'ah-tui-capture:codex_all_events/solarized-dark/default';
 *   import { themes, scripts, loaders } from 'ah-tui-capture:index';
 *
 * A capture is the real `ah` viewer replaying a scenario's recording (the
 * `session.ahr` that `ah-recording` keeps, recording it first on a miss) in
 * the Agent Activity UI (its one style, AAT-AREQ7) in one TUI theme,
 * driven by a key script
 * (`webui/app/src/stories/tui/scripts/<script>.json`): each step's screen as
 * ANSI and as plain text. It is produced once by
 * `scripts/capture-tui-stories.sh` and cached under `target/tui-captures/`,
 * keyed by the recording's key, the capture tool, the key script, the theme
 * and the `ah` binary (its path, version, size and modification time, so a
 * worktree's rebuilt `ah` captures again). As with the recordings, nothing
 * falls back to stale or hand-written data.
 */

import { execFileSync, spawn as nodeSpawn, type SpawnOptions } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  readdirSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  COMPLETE,
  RECORDING_AHR,
  createRecordingCache,
  takeCacheLock,
  type RecordingCache,
  type RecordingCacheOptions,
} from './ah-recording-plugin';
import { TUI_THEMES, type TuiCapture, type TuiCaptureRef } from '../src/stories/tui/types';

export { TUI_THEMES };

const PREFIX = 'ah-tui-capture:';
const RESOLVED = '\0ah-tui-capture:';
const INDEX = 'index';

/** The recipe a capture comes from, as the error messages name it. */
const RECIPE = 'just capture-tui-stories';
const CAPTURER = 'scripts/capture-tui-stories.sh';
/** The capture's driver and the native-TUI runner it is built on. */
const DRIVER = 'tests/e2e-tests/acp-client-runs-scenario/tests/tui_capture.rs';
const HARNESS = 'tests/e2e-tests/acp-client-runs-scenario/src/native_tui_harness.rs';
/** The key scripts, one JSON file per script name. */
const SCRIPTS_DIR = 'webui/app/src/stories/tui/scripts';
const CAPTURE_FILE = 'capture.json';

type Spawn = (
  command: string,
  args: readonly string[],
  options: SpawnOptions,
) => {
  on(event: 'close', listener: (code: number | null) => void): unknown;
  on(event: 'error', listener: (error: Error) => void): unknown;
};

export interface TuiCaptureCacheOptions extends RecordingCacheOptions {
  /** Where captures are kept. Default: `<repoRoot>/target/tui-captures`. */
  captureRoot?: string;
  /** The recordings the captures replay. Default: one over the same options. */
  recordings?: RecordingCache;
  /** Starts the capture tool. */
  spawnCapture?: Spawn;
  /** `ah agent replay --help` of an `ah` (default: runs it). */
  replayHelp?: (ahPath: string) => string;
}

export interface TuiCaptureCache {
  /** The key scripts in the checkout (their names). */
  scripts(): string[];
  /** The cache key of a capture (throws when a tool or input is missing). */
  key(ref: TuiCaptureRef): string;
  /** The capture, capturing it (and recording the scenario) first on a miss. */
  capture(ref: TuiCaptureRef): Promise<TuiCapture>;
  /** The files whose change changes the key. */
  inputs(scenario: string, script: string): string[];
}

function parseId(id: string): TuiCaptureRef {
  const parts = id.split('/');
  if (parts.length !== 3 || parts.some(part => part === '')) {
    throw new Error(
      `ah-tui-capture:${id}: expected ah-tui-capture:<scenario>/<theme>/<script> ` +
        `(themes: ${TUI_THEMES.join(', ')})`,
    );
  }
  const [scenario, theme, script] = parts as [string, string, string];
  return { scenario, theme, script };
}

/** The module id part of a capture: `<scenario>/<theme>/<script>`. */
export function captureId(ref: TuiCaptureRef): string {
  return `${ref.scenario}/${ref.theme}/${ref.script}`;
}

/** The capture's shape, checked against the script it ran (a wrong file is an error, not data). */
function checkCapture(raw: unknown, scriptSteps: string[], where: string): TuiCapture {
  const capture = raw as Partial<TuiCapture> | null;
  const steps = capture?.steps;
  if (
    !capture ||
    typeof capture.cols !== 'number' ||
    typeof capture.rows !== 'number' ||
    !Array.isArray(steps) ||
    steps.some(
      step =>
        typeof step?.name !== 'string' ||
        typeof step.ansi !== 'string' ||
        typeof step.text !== 'string',
    )
  ) {
    throw new Error(`${where}: not a capture (cols, rows and steps with name, ansi and text)`);
  }
  const names = steps.map(step => step.name);
  if (names.join('\0') !== scriptSteps.join('\0')) {
    throw new Error(
      `${where}: its steps (${names.join(', ')}) are not the script's (${scriptSteps.join(', ')})`,
    );
  }
  return capture as TuiCapture;
}

export function createTuiCaptureCache(options: TuiCaptureCacheOptions): TuiCaptureCache {
  const repoRoot = resolve(options.repoRoot);
  const captureRoot = options.captureRoot ?? join(repoRoot, 'target', 'tui-captures');
  const env = options.env ?? process.env;
  const recordings = options.recordings ?? createRecordingCache(options);
  const spawn: Spawn = options.spawnCapture ?? nodeSpawn;
  const replayHelp =
    options.replayHelp ??
    ((ahPath: string) =>
      execFileSync(ahPath, ['agent', 'replay', '--help'], {
        env,
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'pipe'],
        timeout: 60_000,
      }));
  // Per process: whether each `ah` has `agent replay --ui`.
  const replayUi = new Map<string, boolean>();
  /** Fails early, by name, when the `ah` in use predates `ah agent replay --ui`. */
  const requireReplayUi = (ah: { path: string; version: string }, where: string) => {
    let ok = replayUi.get(ah.path);
    if (ok === undefined) {
      try {
        ok = /--ui\b/.test(replayHelp(ah.path));
      } catch {
        ok = false;
      }
      replayUi.set(ah.path, ok);
    }
    if (!ok) {
      throw new Error(
        `${where}: ${ah.path} (${ah.version}) has no \`ah agent replay --ui\`, which the captures need. ` +
          'Build `ah` from this checkout (its target/debug or target/release build is used before ' +
          'the one on PATH) or set AH to one that has it.',
      );
    }
  };
  const lockTimeoutMs = options.lockTimeoutMs ?? 15 * 60_000;

  const scriptFile = (script: string) => join(repoRoot, SCRIPTS_DIR, `${script}.json`);

  const scripts = (): string[] => {
    try {
      return readdirSync(join(repoRoot, SCRIPTS_DIR))
        .filter(file => file.endsWith('.json'))
        .map(file => file.slice(0, -'.json'.length))
        .sort();
    } catch {
      return [];
    }
  };

  const scriptSteps = (script: string): string[] => {
    const file = scriptFile(script);
    let parsed: { steps?: { name?: unknown }[] };
    try {
      parsed = JSON.parse(readFileSync(file, 'utf8')) as typeof parsed;
    } catch (error) {
      throw new Error(
        `ah-tui-capture: the key script ${file} cannot be read: ${(error as Error).message}`,
      );
    }
    const steps = (parsed.steps ?? []).map(step => step.name);
    if (steps.length === 0 || steps.some(name => typeof name !== 'string')) {
      throw new Error(`ah-tui-capture: the key script ${file} has no named steps`);
    }
    return steps as string[];
  };

  const inputs = (scenario: string, script: string): string[] => [
    ...recordings.inputs(scenario),
    join(repoRoot, CAPTURER),
    join(repoRoot, DRIVER),
    join(repoRoot, HARNESS),
    scriptFile(script),
  ];

  const key = (ref: TuiCaptureRef): string => {
    const { scenario, theme, script } = ref;
    if (!(TUI_THEMES as readonly string[]).includes(theme)) {
      throw new Error(`ah-tui-capture: unknown TUI theme ${theme} (${TUI_THEMES.join(', ')})`);
    }
    const hash = createHash('sha256');
    hash.update(`recording\0${recordings.key(scenario)}\0theme\0${theme}\0script\0${script}\0`);
    for (const file of inputs(scenario, script).slice(recordings.inputs(scenario).length)) {
      if (!existsSync(file)) {
        throw new Error(
          `ah-tui-capture:${captureId(ref)}: ${file.slice(repoRoot.length + 1)} ` +
            `is not in this checkout; captures come from \`${RECIPE}\` (${CAPTURER}).`,
        );
      }
      hash.update(`${file.slice(repoRoot.length)}\0`);
      hash.update(readFileSync(file));
      hash.update('\0');
    }
    // The binary that draws the TUI: a worktree's rebuilt `ah` has the same
    // version line, so its size and modification time count too.
    const ah = recordings.tool(scenario, 'ah', 'AH');
    const stat = statSync(ah.path);
    hash.update(`ah\0${ah.path}\0${ah.version}\0${stat.size}\0${stat.mtimeMs}\0`);
    return `${scenario}-${theme}-${script}-${hash.digest('hex').slice(0, 20)}`;
  };

  const complete = (dir: string) => existsSync(join(dir, COMPLETE));

  const run = (args: string[], ahPath: string, log: string, where: string): Promise<void> =>
    new Promise((resolveRun, reject) => {
      const logFd = openSync(log, 'w');
      const child = spawn(join(repoRoot, CAPTURER), args, {
        cwd: repoRoot,
        env: { ...env, AH: ahPath },
        stdio: ['ignore', logFd, logFd],
      });
      child.on('error', reject);
      child.on('close', code => {
        if (code === 0) resolveRun();
        else reject(new Error(`${where}: \`${RECIPE}\` exited ${code}; its log is ${log}`));
      });
    });

  const pending = new Map<string, Promise<TuiCapture>>();

  const capture = (ref: TuiCaptureRef): Promise<TuiCapture> => {
    const { scenario, theme, script } = ref;
    const id = key(ref);
    let job = pending.get(id);
    if (!job) {
      job = (async () => {
        const where = `ah-tui-capture:${captureId(ref)}`;
        const steps = scriptSteps(script);
        const dir = join(captureRoot, id);
        const read = () =>
          checkCapture(
            JSON.parse(readFileSync(join(dir, CAPTURE_FILE), 'utf8')),
            steps,
            join(dir, CAPTURE_FILE),
          );
        if (complete(dir)) return read();
        const recording = await recordings.ensure(scenario);
        const ahr = join(recording, RECORDING_AHR);
        if (!existsSync(ahr))
          throw new Error(`${where}: the recording ${recording} has no ${RECORDING_AHR}`);
        mkdirSync(captureRoot, { recursive: true });
        const release = await takeCacheLock(
          join(captureRoot, `${id}.lock`),
          () => complete(dir),
          lockTimeoutMs,
        );
        if (!release) return read();
        try {
          if (complete(dir)) return read();
          const tmp = join(captureRoot, `.${id}.tmp-${process.pid}`);
          rmSync(tmp, { recursive: true, force: true });
          mkdirSync(tmp, { recursive: true });
          try {
            const out = join(tmp, CAPTURE_FILE);
            const log = join(captureRoot, `${id}.log`);
            const ah = recordings.tool(scenario, 'ah', 'AH');
            requireReplayUi(ah, where);
            await run(
              ['--ahr', ahr, '--theme', theme, '--script', scriptFile(script), '--out', out],
              ah.path,
              log,
              where,
            );
            if (!existsSync(out))
              throw new Error(`${where}: \`${RECIPE}\` wrote no capture; see ${log}`);
            checkCapture(JSON.parse(readFileSync(out, 'utf8')), steps, out);
            if (complete(dir)) return read();
            writeFileSync(join(tmp, COMPLETE), `${new Date().toISOString()}\n`);
            rmSync(dir, { recursive: true, force: true });
            renameSync(tmp, dir);
            return read();
          } finally {
            rmSync(tmp, { recursive: true, force: true });
          }
        } finally {
          release();
        }
      })();
      pending.set(id, job);
      job.then(
        () => pending.delete(id),
        () => pending.delete(id),
      );
    }
    return job;
  };

  return { scripts, key, capture, inputs };
}

/** The repository root, from this file (webui/app/vite/). */
const DEFAULT_REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../..');

/** The plugin (a minimal Vite/Rollup shape, so Storybook's and Vitest's Vite both take it). */
export function ahTuiCapturePlugin(options: Partial<TuiCaptureCacheOptions> = {}) {
  const repoRoot = options.repoRoot ?? DEFAULT_REPO_ROOT;
  const recordings = options.recordings ?? createRecordingCache({ repoRoot, ...options });
  const cache = createTuiCaptureCache({ repoRoot, ...options, recordings });
  return {
    name: 'ah-tui-capture',
    enforce: 'pre' as const,
    resolveId(id: string) {
      return id.startsWith(PREFIX) ? `${RESOLVED}${id.slice(PREFIX.length)}` : null;
    },
    async load(this: { addWatchFile(file: string): void }, id: string) {
      if (!id.startsWith(RESOLVED)) return null;
      const name = id.slice(RESOLVED.length);
      if (name === INDEX) {
        const scenarios = recordings.scenarios().map(scenario => scenario.name);
        const scripts = cache.scripts();
        const loaders = scenarios
          .flatMap(scenario =>
            TUI_THEMES.flatMap(theme =>
              scripts.map(script => {
                const ref = captureId({ scenario, theme, script });
                return `  ${JSON.stringify(ref)}: () => import(${JSON.stringify(PREFIX + ref)}).then(m => m.default),`;
              }),
            ),
          )
          .join('\n');
        return (
          `export const themes = ${JSON.stringify(TUI_THEMES)};\n` +
          `export const scripts = ${JSON.stringify(scripts)};\n` +
          `export const scenarios = ${JSON.stringify(scenarios)};\n` +
          `export const loaders = {\n${loaders}\n};\n`
        );
      }
      const ref = parseId(name);
      const { scenario, script } = ref;
      for (const file of cache.inputs(scenario, script)) {
        if (existsSync(file)) this.addWatchFile(file);
      }
      const captured = await cache.capture(ref);
      return `export default JSON.parse(${JSON.stringify(JSON.stringify(captured))});\n`;
    },
  };
}

export default ahTuiCapturePlugin;
