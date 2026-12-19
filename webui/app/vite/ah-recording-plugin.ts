/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `ah-recording`: the Vite plugin that serves recorded sessions to Storybook
 * and Vitest (specs/WebUI-Testing-Architecture.md, WTA-AREQ13, amendment of
 * 2026-11-19: "the conversions to json won't have to be committed as they just
 * duplicate what's in the scenario file. A local caching mechanism can ensure
 * they are created once").
 *
 *   import recording from 'ah-recording:codex_all_events';
 *   import { scenarios, loaders } from 'ah-recording:index';
 *
 * A story names a scenario; the plugin resolves it to the JSON bundle of its
 * recording (the wire and feed events, the PTY frames, the LLM traffic list and
 * exchanges, and the meta). On a cache miss it runs the recorder pipeline once
 * (`just record-webui-fixtures <name>`, i.e. scripts/record-webui-fixtures.sh,
 * about a minute; the first run also compiles the interactive driver) under a lock, so parallel workers do not race, and keeps the result
 * in `target/webui-recordings/<key>/` (gitignored). The key hashes the
 * scenario file, the exporter (scripts/ahr-to-webui-fixtures.py), the recorder
 * script, the interactive driver (the native-TUI runner's `webui_recording`
 * test, and the runner's `native_tui_harness.rs` it drives the PTY with), the
 * terminal keyframes' builder (crates/ah-recorder/src/keyframes.rs) and the versions of `ah` and of the agent CLI, so editing any of them
 * records again; a recording made before the interactive driver is never
 * reused. A missing tool fails the import with a message naming the
 * recipe and the tool; nothing ever falls back to stale or hand-written data.
 *
 * `ah-recording:index` lists every recordable scenario (the recorder's own
 * `--list`: tests/scenarios/webui-state/ and the session-format parity
 * scenarios), whether it is recorded already, and a lazy loader per scenario
 * (the stories' scenario picker): only a pick that is not recorded yet records.
 */

import { spawn as nodeSpawn, execFileSync, type SpawnOptions } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  accessSync,
  constants,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { delimiter, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const PREFIX = 'ah-recording:';
const RESOLVED = '\0ah-recording:';
const INDEX = 'index';

/** The recipe a recording comes from, as the error messages name it. */
const RECIPE = 'just record-webui-fixtures';
const RECORDER = 'scripts/record-webui-fixtures.sh';
const EXPORTER = 'scripts/ahr-to-webui-fixtures.py';
/** The interactive session's driver, on the repository's native-TUI runner. */
const DRIVER = 'tests/e2e-tests/acp-client-runs-scenario/tests/webui_recording.rs';
/** The native-TUI runner the driver is built on (its PTY, input and quit handling). */
const HARNESS = 'tests/e2e-tests/acp-client-runs-scenario/src/native_tui_harness.rs';
/** The terminal keyframes' builder the recorder runs (TDP-AREQ7), and its tool. */
const KEYFRAMES = [
  'crates/ah-recorder/src/keyframes.rs',
  'crates/ah-recorder/src/bin/ahr_keyframes.rs',
];

/** The files of a recording, by the bundle field each fills. */
export const RECORDING_FILES = {
  meta: 'meta.json',
  wireEvents: 'events.wire.json',
  feedEvents: 'events.feed.json',
  ptyFrames: 'pty-sse.json',
  trafficList: 'llm-traffic.list.json',
  trafficExchanges: 'llm-traffic.exchanges.json',
  keyframes: 'keyframes.json',
} as const;

/**
 * The recording itself, kept beside its exports: the TUI captures replay it in
 * the real viewer (WTA-AREQ15, vite/ah-tui-capture-plugin.ts).
 */
export const RECORDING_AHR = 'session.ahr';

/** What a finished recording's directory holds. */
const REQUIRED_FILES = [...Object.values(RECORDING_FILES), RECORDING_AHR];

/** Written last into a finished recording's directory. */
export const COMPLETE = '.complete';

/** The agent CLI each recorder agent runs, and the environment variable that overrides it. */
const AGENT_TOOL: Record<string, { tool: string; env: string }> = {
  codex: { tool: 'codex', env: 'CODEX' },
  claude: { tool: 'claude', env: 'CLAUDE' },
};
/** What the recorder needs besides `ah` and the agent CLI. */
const RECORDER_TOOLS = ['cargo', 'curl', 'git', 'python3'];

export interface RecordableScenario {
  name: string;
  /** The recorder's agent: `codex` or `claude`. */
  agent: string;
  /** The scenario file, relative to the repository root. */
  scenario: string;
}

type Spawn = (
  command: string,
  args: readonly string[],
  options: SpawnOptions,
) => {
  on(event: 'close', listener: (code: number | null) => void): unknown;
  on(event: 'error', listener: (error: Error) => void): unknown;
};

export interface RecordingCacheOptions {
  /** The repository root. */
  repoRoot: string;
  /** Where recordings are kept. Default: `<repoRoot>/target/webui-recordings`. */
  cacheRoot?: string;
  /** Runs a short command for its output (`--version`, `--list`). */
  exec?: (command: string, args: readonly string[]) => string;
  /** Starts the recorder. */
  spawn?: Spawn;
  /** The environment the tools are looked up in. */
  env?: NodeJS.ProcessEnv;
  /** How long a worker waits for another's recording. Default: 15 minutes. */
  lockTimeoutMs?: number;
}

export interface RecordingCache {
  /** The recordable scenarios. */
  scenarios(): RecordableScenario[];
  /** The cache key of a scenario's recording (throws when a tool is missing). */
  key(name: string): string;
  /** Whether the scenario's recording is in the cache. */
  isRecorded(name: string): boolean;
  /** The directory of the scenario's recording, recording it first on a miss. */
  ensure(name: string): Promise<string>;
  /** The recording as the bundle a story imports. */
  bundle(name: string): Promise<Record<keyof typeof RECORDING_FILES, unknown>>;
  /** The files whose change changes the key (the dev server watches them). */
  inputs(name: string): string[];
  /**
   * A tool the pipeline runs, located as the recorder locates it (`AH`, `CODEX`
   * … override PATH), with its `--version` line; `name` is the scenario the
   * error message names. Throws {@link MissingToolError} when it is missing.
   */
  tool(name: string, tool: string, override?: string): { path: string; version: string };
}

/** A tool the recorder needs is not installed. */
export class MissingToolError extends Error {}

/**
 * The recordings that failed in this process, by key, with their error: kept in
 * the environment, which Vitest's global setup and the plugin share.
 */
const FAILED_ENV = 'AH_RECORDING_FAILED';
function failures(env: NodeJS.ProcessEnv): Record<string, string> {
  try {
    return JSON.parse(env[FAILED_ENV] ?? '{}') as Record<string, string>;
  } catch {
    return {};
  }
}

const sleep = (ms: number) => new Promise(done => setTimeout(done, ms));

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === 'EPERM';
  }
}

/**
 * Takes a cache entry's lock directory, waiting while a live worker holds it,
 * so parallel workers do not produce the same entry twice. Returns the release,
 * or `null` when `done()` says another worker finished the entry meanwhile. A
 * lock whose owner died is stale and broken.
 */
export async function takeCacheLock(
  lockDir: string,
  done: () => boolean,
  timeoutMs: number,
): Promise<(() => void) | null> {
  const started = Date.now();
  for (;;) {
    try {
      mkdirSync(lockDir);
      writeFileSync(join(lockDir, 'pid'), String(process.pid));
      return () => rmSync(lockDir, { recursive: true, force: true });
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error;
    }
    if (done()) return null;
    let owner = NaN;
    try {
      owner = Number(readFileSync(join(lockDir, 'pid'), 'utf8'));
    } catch {
      /* being written */
    }
    if (Number.isFinite(owner) && owner > 0 && !alive(owner)) {
      rmSync(lockDir, { recursive: true, force: true });
      continue;
    }
    if (Date.now() - started > timeoutMs) {
      throw new Error(`timed out waiting for the cache lock ${lockDir}`);
    }
    await sleep(250);
  }
}

/**
 * The recordings being made in this process, by cache root and scenario. One
 * map for the process, not one per cache: Storybook and Vitest create a cache
 * for each plugin (`ah-recording`, `ah-tui-capture`), and a second cache that
 * waited on the first's file lock would wait on its own process, and time out.
 */
const IN_FLIGHT = new Map<string, Promise<string>>();

/** Tools the workspace builds; its own build is used before the one on PATH. */
const WORKSPACE_BUILT = new Set(['ah']);

export function createRecordingCache(options: RecordingCacheOptions): RecordingCache {
  const repoRoot = resolve(options.repoRoot);
  const cacheRoot = options.cacheRoot ?? join(repoRoot, 'target', 'webui-recordings');
  const env = options.env ?? process.env;
  const exec =
    options.exec ??
    ((command: string, args: readonly string[]) =>
      execFileSync(command, [...args], {
        cwd: repoRoot,
        env,
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'pipe'],
        timeout: 60_000,
      }));
  const spawn: Spawn = options.spawn ?? nodeSpawn;
  const lockTimeoutMs = options.lockTimeoutMs ?? 15 * 60_000;

  // Per process: the tools' locations and versions, and the scenario list.
  const located = new Map<string, string | null>();
  const versions = new Map<string, string>();
  let listed: RecordableScenario[] | undefined;

  const which = (tool: string, override?: string): string | null => {
    const cacheKey = `${tool}:${override ?? ''}`;
    if (located.has(cacheKey)) return located.get(cacheKey) ?? null;
    let found: string | null = null;
    const explicit = override ? env[override] : undefined;
    // The checkout's own build of a tool it builds (newest first), so that
    // captures and recordings use the code being reviewed, not an older
    // installed binary that lacks its flags; then PATH.
    const built = WORKSPACE_BUILT.has(tool)
      ? ['debug', 'release']
          .map(profile => join(env['CARGO_TARGET_DIR'] ?? join(repoRoot, 'target'), profile, tool))
          .filter(path => existsSync(path))
          .sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)
      : [];
    const candidates = explicit
      ? [explicit]
      : [...built, ...(env['PATH'] ?? '').split(delimiter).map(dir => join(dir, tool))];
    for (const candidate of candidates) {
      try {
        accessSync(candidate, constants.X_OK);
        found = candidate;
        break;
      } catch {
        /* next */
      }
    }
    located.set(cacheKey, found);
    return found;
  };

  const missing = (name: string, tool: string): MissingToolError =>
    new MissingToolError(
      `ah-recording:${name}: cannot record the scenario: \`${tool}\` is not on PATH. ` +
        `Its recording comes from \`${RECIPE} ${name}\` (${RECORDER}), which needs it; ` +
        'run Storybook and Vitest inside `nix develop`. No stale or hand-written data is served instead.',
    );

  const requireTool = (name: string, tool: string, override?: string): string => {
    const path = which(tool, override);
    if (!path) throw missing(name, tool);
    return path;
  };

  const version = (name: string, tool: string, override?: string): string => {
    const path = requireTool(name, tool, override);
    const cached = versions.get(path);
    if (cached !== undefined) return cached;
    const line = exec(path, ['--version']).split('\n')[0]?.trim() ?? '';
    versions.set(path, line);
    return line;
  };

  const scenarios = (): RecordableScenario[] => {
    if (listed) return listed;
    requireTool(INDEX, 'python3');
    const out = exec(join(repoRoot, RECORDER), ['--list']);
    listed = out
      .split('\n')
      .map(line => line.split('\t'))
      .filter((parts): parts is [string, string, string] => parts.length === 3)
      .map(([name, agent, scenario]) => ({ name, agent, scenario }));
    return listed;
  };

  const scenario = (name: string): RecordableScenario => {
    const found = scenarios().find(candidate => candidate.name === name);
    if (!found) {
      throw new Error(
        `ah-recording:${name}: no recordable scenario of that name (${RECORDER} --list names them: ` +
          'tests/scenarios/webui-state/<name>.yaml with `server.llmApiStyle` and a user prompt, ' +
          'and the session-format parity scenarios).',
      );
    }
    return found;
  };

  const inputs = (name: string): string[] => [
    join(repoRoot, scenario(name).scenario),
    join(repoRoot, EXPORTER),
    join(repoRoot, RECORDER),
    join(repoRoot, DRIVER),
    join(repoRoot, HARNESS),
    ...KEYFRAMES.map(file => join(repoRoot, file)),
  ];

  const key = (name: string): string => {
    const found = scenario(name);
    const agent = AGENT_TOOL[found.agent];
    if (!agent) throw new Error(`ah-recording:${name}: unknown recorder agent ${found.agent}`);
    for (const tool of RECORDER_TOOLS) requireTool(name, tool);
    const hash = createHash('sha256');
    hash.update(`name\0${name}\0agent\0${found.agent}\0`);
    for (const file of inputs(name)) {
      hash.update(`${file.slice(repoRoot.length)}\0`);
      hash.update(readFileSync(file));
      hash.update('\0');
    }
    hash.update(`ah\0${version(name, 'ah', 'AH')}\0`);
    hash.update(`${agent.tool}\0${version(name, agent.tool, agent.env)}\0`);
    return `${name}-${hash.digest('hex').slice(0, 20)}`;
  };

  const complete = (dir: string) => existsSync(join(dir, COMPLETE));

  const isRecorded = (name: string): boolean => {
    try {
      return complete(join(cacheRoot, key(name)));
    } catch {
      return false;
    }
  };

  const lock = (lockDir: string, done: () => boolean) =>
    takeCacheLock(lockDir, done, lockTimeoutMs);

  const record = (name: string, out: string, log: string): Promise<void> =>
    new Promise((resolveRun, reject) => {
      const logFd = openSync(log, 'w');
      const child = spawn(join(repoRoot, RECORDER), [name], {
        cwd: repoRoot,
        env: { ...env, WEBUI_RECORDING_OUT: out },
        stdio: ['ignore', logFd, logFd],
      });
      child.on('error', reject);
      child.on('close', code => {
        if (code === 0) resolveRun();
        else
          reject(
            new Error(
              `ah-recording:${name}: \`${RECIPE} ${name}\` exited ${code}; its log is ${log}`,
            ),
          );
      });
    });

  const ensure = (name: string): Promise<string> => {
    // One recording per scenario at a time in this process too, across caches.
    const slot = `${cacheRoot}\0${name}`;
    let run = IN_FLIGHT.get(slot);
    if (!run) {
      run = (async () => {
        const id = key(name);
        const dir = join(cacheRoot, id);
        if (complete(dir)) return dir;
        // A recording that already failed in this process (Vitest's global
        // setup) is not run again by each import: they fail with its error.
        const failed = failures(env)[id];
        if (failed) throw new Error(failed);
        mkdirSync(cacheRoot, { recursive: true });
        const release = await lock(join(cacheRoot, `${id}.lock`), () => complete(dir));
        if (!release) return dir;
        try {
          if (complete(dir)) return dir;
          const tmp = join(cacheRoot, `.${id}.tmp-${process.pid}`);
          rmSync(tmp, { recursive: true, force: true });
          mkdirSync(tmp, { recursive: true });
          try {
            await record(name, tmp, join(cacheRoot, `${id}.log`)).catch((error: Error) => {
              env[FAILED_ENV] = JSON.stringify({ ...failures(env), [id]: error.message });
              throw error;
            });
            for (const file of REQUIRED_FILES) {
              if (!existsSync(join(tmp, file))) {
                throw new Error(
                  `ah-recording:${name}: \`${RECIPE} ${name}\` wrote no ${file}; see ${join(cacheRoot, `${id}.log`)}`,
                );
              }
            }
            // A worker that broke a stale lock may have finished first: keep its
            // recording rather than replace a directory others may be reading.
            if (complete(dir)) return dir;
            writeFileSync(join(tmp, COMPLETE), `${new Date().toISOString()}\n`);
            rmSync(dir, { recursive: true, force: true });
            renameSync(tmp, dir);
            return dir;
          } finally {
            // A failed run leaves nothing a later resolution could take for a recording.
            rmSync(tmp, { recursive: true, force: true });
          }
        } finally {
          release();
        }
      })();
      IN_FLIGHT.set(slot, run);
      run.then(
        () => IN_FLIGHT.delete(slot),
        () => IN_FLIGHT.delete(slot),
      );
    }
    return run;
  };

  const bundle = async (name: string) => {
    const dir = await ensure(name);
    const read = (file: string) => JSON.parse(readFileSync(join(dir, file), 'utf8')) as unknown;
    return {
      meta: read(RECORDING_FILES.meta),
      wireEvents: read(RECORDING_FILES.wireEvents),
      feedEvents: read(RECORDING_FILES.feedEvents),
      ptyFrames: read(RECORDING_FILES.ptyFrames),
      trafficList: read(RECORDING_FILES.trafficList),
      trafficExchanges: read(RECORDING_FILES.trafficExchanges),
      keyframes: read(RECORDING_FILES.keyframes),
    };
  };

  const tool = (name: string, toolName: string, override?: string) => ({
    path: requireTool(name, toolName, override),
    version: version(name, toolName, override),
  });

  return { scenarios, key, isRecorded, ensure, bundle, inputs, tool };
}

/** The repository root, from this file (webui/app/vite/). */
const DEFAULT_REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../..');

/** The plugin (a minimal Vite/Rollup shape, so Storybook's and Vitest's Vite both take it). */
export function ahRecordingPlugin(options: Partial<RecordingCacheOptions> = {}) {
  const cache = createRecordingCache({ repoRoot: DEFAULT_REPO_ROOT, ...options });
  return {
    name: 'ah-recording',
    enforce: 'pre' as const,
    resolveId(id: string) {
      return id.startsWith(PREFIX) ? `${RESOLVED}${id.slice(PREFIX.length)}` : null;
    },
    async load(this: { addWatchFile(file: string): void }, id: string) {
      if (!id.startsWith(RESOLVED)) return null;
      const name = id.slice(RESOLVED.length);
      if (name === INDEX) {
        const list = cache.scenarios().map(scenario => ({
          ...scenario,
          recorded: cache.isRecorded(scenario.name),
        }));
        const loaders = list
          .map(
            scenario =>
              `  ${JSON.stringify(scenario.name)}: () => import(${JSON.stringify(PREFIX + scenario.name)}).then(m => m.default),`,
          )
          .join('\n');
        return `export const scenarios = ${JSON.stringify(list)};\nexport const loaders = {\n${loaders}\n};\n`;
      }
      for (const file of cache.inputs(name)) this.addWatchFile(file);
      const recording = await cache.bundle(name);
      return `export default JSON.parse(${JSON.stringify(JSON.stringify(recording))});\n`;
    },
  };
}

export default ahRecordingPlugin;
