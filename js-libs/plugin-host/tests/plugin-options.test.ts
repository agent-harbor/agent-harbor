// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * "plugin options reach activate and updates reach the plugin" (PMON-M2,
 * milestones/2026-11-04-Promotion-Monitor.milestones.org; PF-AREQ2 in
 * specs/Plugin-Framework.md § Plugin Options).
 *
 * The `options-probe` fixture plugin declares a `duration`, an `int`, a `json`
 * and a required `string` option and pushes what it sees as its web frame: the
 * options at `activate`, the object each `onOptionsChanged` call receives, its
 * worker thread and a counter that survives only if the worker is not
 * restarted. It runs on real worker threads through the {@link LiveServiceHost}
 * the deployed host is built on, and through the `serve.ts` process itself (the
 * enablement file it reads at spawn and the `plugin/options` lines the server
 * writes to its stdin).
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { spawn } from 'node:child_process';
import {
  appendFileSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { CapabilityBroker } from '../src/capabilities.js';
import { LiveServiceHost, type CollectedFrame, type FrameOrigin } from '../src/live-services.js';
import { InstallRejected, hostContractV1, planInstall } from '../src/marketplace.js';
import {
  PLUGIN_OPTION_INVALID,
  PLUGIN_OPTION_MISSING,
  type PluginOptionDiagnostic,
  checkOptionValue,
  isConfigDuration,
  parseOptionDecls,
  resolvePluginOptions,
} from '../src/plugin-options.js';
import { validateMessage } from '../src/protocol.js';
import { fixturePluginsDir, loadGolden } from './helpers.js';

// Real worker threads and a child process on a loaded host.
vi.setConfig({ testTimeout: 120_000 });

const OPTIONS_DIR = fixturePluginsDir('plugins-options');
const PLUGIN = 'options-probe';
const PLUGIN_DIR = join(OPTIONS_DIR, PLUGIN);
const MANIFEST = JSON.parse(readFileSync(join(PLUGIN_DIR, 'ah-plugin.json'), 'utf8')) as Record<
  string,
  unknown
>;

const CAMPAIGNS = { 'promote-gui-assert@promotions': ['metacraft-labs/GuiAssert'] };

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  const name = context.task.name.replace(/[^A-Za-z0-9]+/g, '-').slice(0, 60);
  logPath = join(tmpdir(), `ah-plugin-host-plugin-options-${name}-${process.pid}.log`);
  writeFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

// ---- what the probe reports ---------------------------------------------------

interface ProbeFrame {
  reason: 'activate' | 'changed';
  options: Record<string, unknown>;
  changes: number;
  thread: number;
  tenant: string | null;
  scope: string;
  frozen: boolean;
  current: boolean;
}

/** A live host whose probe frames and option reports the test collects. */
function liveHost(): {
  host: LiveServiceHost;
  frames: (tenant: string | undefined) => ProbeFrame[];
  diagnostics: PluginOptionDiagnostic[];
} {
  const collected: { origin: FrameOrigin; frame: ProbeFrame }[] = [];
  const diagnostics: PluginOptionDiagnostic[] = [];
  const caps = new CapabilityBroker();
  for (const t of ['t1', 't2']) caps.installFromManifest(t, PLUGIN, {});
  const host = new LiveServiceHost({
    caps,
    onConsumerFrame: (_plugin, frame: CollectedFrame, origin) => {
      const parsed = JSON.parse(frame.html ?? '{}') as ProbeFrame;
      log(`frame ${origin.scope}/${origin.tenant ?? '-'}: ${frame.html}`);
      collected.push({ origin, frame: parsed });
    },
    onOptionDiagnostic: d => {
      log(`diagnostic ${JSON.stringify(d)}`);
      diagnostics.push(d);
    },
  });
  return {
    host,
    frames: tenant => collected.filter(c => c.origin.tenant === tenant).map(c => c.frame),
    diagnostics,
  };
}

/** Wait until `pred` holds (worker messages arrive asynchronously). */
async function until(pred: () => boolean, what: string): Promise<void> {
  const deadline = Date.now() + 30_000;
  while (!pred()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await new Promise(r => setTimeout(r, 10));
  }
}

// ---- the tests ----------------------------------------------------------------

describe('plugin options reach activate and updates reach the plugin', () => {
  it('activate sees the configured values and the defaults, and no undeclared key', async () => {
    const { host, frames, diagnostics } = liveHost();
    host.setConfiguredOptions('t1', PLUGIN, {
      interval: '10m',
      campaigns: CAMPAIGNS,
      owner: 'ops',
      undeclared: 'never passed',
    });
    try {
      await host.startConsumer(PLUGIN_DIR, 't1');
      const [first] = frames('t1');
      expect(first?.reason).toBe('activate');
      expect(first?.options).toEqual({
        interval: '10m',
        limit: 10,
        campaigns: CAMPAIGNS,
        owner: 'ops',
      });
      expect(first?.frozen, 'ctx.options is frozen').toBe(true);
      expect(diagnostics).toEqual([]);
    } finally {
      await host.shutdown();
    }
  });

  it('an update reaches onOptionsChanged with the new object and the worker is not restarted', async () => {
    const { host, frames } = liveHost();
    host.setConfiguredOptions('t1', PLUGIN, { interval: '10m', owner: 'ops' });
    try {
      await host.startConsumer(PLUGIN_DIR, 't1');
      const thread = host.threadIdOf(PLUGIN, 't1');
      expect(frames('t1')).toHaveLength(1);

      // A reload that changes nothing tells the worker nothing.
      expect(host.updateOptions('t1', PLUGIN, { interval: '10m', owner: 'ops' })).toBe(0);

      expect(host.updateOptions('t1', PLUGIN, { interval: '1m', owner: 'ops', limit: '25' })).toBe(
        1,
      );
      await until(() => frames('t1').length === 2, 'the changed frame');
      const changed = frames('t1')[1]!;
      expect(changed.reason).toBe('changed');
      expect(changed.options).toEqual({ interval: '1m', limit: 25, owner: 'ops' });
      // Same worker, state kept, and ctx.options already replaced.
      expect(changed.thread).toBe(thread);
      expect(host.threadIdOf(PLUGIN, 't1')).toBe(thread);
      expect(changed.changes).toBe(1);
      expect(changed.current).toBe(true);
      expect(changed.frozen).toBe(true);

      // Clearing every value falls back to the defaults.
      expect(host.updateOptions('t1', PLUGIN, {})).toBe(1);
      await until(() => frames('t1').length === 3, 'the cleared frame');
      expect(frames('t1')[2]!.options).toEqual({ interval: '5m', limit: 10 });
      expect(frames('t1')[2]!.changes).toBe(2);
    } finally {
      await host.shutdown();
    }
  });

  it('an invalid value arrives as the default and is reported without the value', async () => {
    const { host, frames, diagnostics } = liveHost();
    host.setConfiguredOptions('t1', PLUGIN, {
      interval: '1h30m',
      limit: 'many-many',
      campaigns: { 'some session': 'not-an-array' },
      owner: 'ops',
    });
    try {
      await host.startConsumer(PLUGIN_DIR, 't1');
      expect(frames('t1')[0]!.options).toEqual({ interval: '5m', limit: 10, owner: 'ops' });
      expect(diagnostics).toEqual(
        ['interval', 'limit', 'campaigns'].map(key => ({
          code: PLUGIN_OPTION_INVALID,
          plugin: PLUGIN,
          key,
          scope: 'tenant:t1',
        })),
      );
      const reported = JSON.stringify(diagnostics);
      for (const value of ['1h30m', 'many-many', 'not-an-array', 'some session']) {
        expect(reported).not.toContain(value);
      }

      // The same holds for an update: the invalid value never reaches the plugin.
      diagnostics.length = 0;
      host.updateOptions('t1', PLUGIN, { interval: 'soon', limit: 3, owner: 'ops' });
      await until(() => frames('t1').length === 2, 'the updated frame');
      expect(frames('t1')[1]!.options).toEqual({ interval: '5m', limit: 3, owner: 'ops' });
      expect(diagnostics.map(d => [d.code, d.key])).toEqual([[PLUGIN_OPTION_INVALID, 'interval']]);
    } finally {
      await host.shutdown();
    }
  });

  it('a required option with no value is reported and the plugin still activates', async () => {
    const { host, frames, diagnostics } = liveHost();
    try {
      await host.startConsumer(PLUGIN_DIR, 't1');
      expect(frames('t1')[0]!.options).toEqual({ interval: '5m', limit: 10 });
      expect(diagnostics).toEqual([
        { code: PLUGIN_OPTION_MISSING, plugin: PLUGIN, key: 'owner', scope: 'tenant:t1' },
      ]);
    } finally {
      await host.shutdown();
    }
  });

  it('a shared-tier worker gets the defaults only', async () => {
    const { host, frames } = liveHost();
    host.setConfiguredOptions('t1', PLUGIN, { interval: '10m', owner: 'ops' });
    try {
      await host.startConsumer(PLUGIN_DIR, undefined, 'shared');
      const [shared] = frames(undefined);
      expect(shared?.scope).toBe('shared');
      expect(shared?.options).toEqual({ interval: '5m', limit: 10 });
      // An update for a tenant does not reach the shared worker.
      expect(host.updateOptions('t1', PLUGIN, { interval: '1m' })).toBe(0);
    } finally {
      await host.shutdown();
    }
  });

  it("another tenant's values never reach this tenant's worker", async () => {
    const { host, frames } = liveHost();
    host.setConfiguredOptions('t1', PLUGIN, { interval: '10m', owner: 'tenant-one' });
    host.setConfiguredOptions('t2', PLUGIN, { interval: '2h', owner: 'tenant-two' });
    try {
      await host.startConsumer(PLUGIN_DIR, 't1');
      await host.startConsumer(PLUGIN_DIR, 't2');
      expect(frames('t1')[0]!.options).toMatchObject({ interval: '10m', owner: 'tenant-one' });
      expect(frames('t2')[0]!.options).toMatchObject({ interval: '2h', owner: 'tenant-two' });

      expect(host.updateOptions('t2', PLUGIN, { interval: '3h', owner: 'tenant-two' })).toBe(1);
      await until(() => frames('t2').length === 2, "t2's update");
      // Give a stray message to t1 time to land before checking there was none.
      await new Promise(r => setTimeout(r, 200));
      expect(frames('t1')).toHaveLength(1);
      expect(host.optionsOf(PLUGIN, 't1')).toMatchObject({ interval: '10m' });
      expect(JSON.stringify(frames('t1'))).not.toContain('tenant-two');
    } finally {
      await host.shutdown();
    }
  });

  it('serve.ts: the enablement file reaches activate and plugin/options reaches the plugin', async () => {
    const repo = fileURLToPath(new URL('../../../', import.meta.url));
    const tsx = join(repo, 'node_modules/.bin/tsx');
    expect(existsSync(tsx), `the repository's tsx (${tsx}); run yarn install`).toBe(true);
    const dir = mkdtempSync(join(tmpdir(), 'plugin-options-serve-'));
    const enablementFile = join(dir, 'enablement.json');
    writeFileSync(
      enablementFile,
      JSON.stringify({
        tenants: { t1: [PLUGIN], t2: [PLUGIN] },
        options: {
          t1: { [PLUGIN]: { interval: '10m', owner: 'tenant-one' } },
          t2: { [PLUGIN]: { interval: 'not-a-duration', owner: 'tenant-two' } },
        },
      }),
    );
    const child = spawn(tsx, [fileURLToPath(new URL('../src/serve.ts', import.meta.url))], {
      env: {
        ...process.env,
        AH_PLUGIN_HOST_PLUGINS_DIR: OPTIONS_DIR,
        AH_PLUGIN_HOST_ENABLEMENT_FILE: enablementFile,
      },
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    let stderr = '';
    child.stderr.on('data', (d: Buffer) => {
      stderr += d.toString();
      log(`stderr: ${d.toString().trimEnd()}`);
    });
    const frames: { tenant: string; frame: ProbeFrame }[] = [];
    let ready = false;
    try {
      await new Promise<void>((resolve, reject) => {
        child.on('exit', code => reject(new Error(`serve.ts exited with ${code} before ready`)));
        createInterface({ input: child.stdout }).on('line', line => {
          log(`stdout: ${line}`);
          const msg = JSON.parse(line) as {
            method: string;
            params: Record<string, unknown>;
            tenant?: string;
          };
          if (msg.method === 'panel/web/frame') {
            frames.push({
              tenant: msg.tenant ?? '',
              frame: JSON.parse(String(msg.params['html'])) as ProbeFrame,
            });
          } else if (msg.method === 'ready') {
            ready = true;
            resolve();
          }
        });
      });
      const of = (t: string) => frames.filter(f => f.tenant === t).map(f => f.frame);
      expect(of('t1')[0]!.options).toEqual({ interval: '10m', limit: 10, owner: 'tenant-one' });
      expect(of('t2')[0]!.options).toEqual({ interval: '5m', limit: 10, owner: 'tenant-two' });
      expect(stderr).toContain(
        `plugin_option_invalid plugin=${PLUGIN} key=interval scope=tenant:t2`,
      );
      expect(stderr).not.toContain('not-a-duration');

      // The server's `plugin/options` line, as the supervisor writes it.
      const update = {
        method: 'plugin/options',
        tenant: 't1',
        params: { plugin: PLUGIN, tenant: 't1', options: { interval: '1m', owner: 'tenant-one' } },
      };
      expect(validateMessage({ method: update.method, params: update.params }).valid).toBe(true);
      const thread = of('t1')[0]!.thread;
      child.stdin.write(`${JSON.stringify(update)}\n`);
      await until(() => of('t1').length === 2, 'the plugin/options frame');
      const changed = of('t1')[1]!;
      expect(changed.reason).toBe('changed');
      expect(changed.options).toEqual({ interval: '1m', limit: 10, owner: 'tenant-one' });
      expect(changed.thread).toBe(thread);
      expect(changed.changes).toBe(1);
      expect(child.exitCode, 'the host was not restarted').toBeNull();
      // t2 heard nothing.
      await new Promise(r => setTimeout(r, 200));
      expect(of('t2')).toHaveLength(1);
    } finally {
      expect(ready).toBe(true);
      child.kill('SIGTERM');
    }
  });
});

describe('option declarations and values', () => {
  it('install rejects an invalid declaration, naming the option', () => {
    const host = hostContractV1();
    const reject = (options: unknown): string[] => {
      try {
        planInstall(host, { id: 'opts', version: '0.1.0', options });
      } catch (err) {
        expect(err).toBeInstanceOf(InstallRejected);
        const reason = (err as InstallRejected).reason;
        expect(reason.kind).toBe('invalid-options');
        return reason.kind === 'invalid-options' ? reason.errors : [];
      }
      throw new Error(`accepted ${JSON.stringify(options)}`);
    };
    expect(reject([{ key: 'k', type: 'float' }])[0]).toMatch(/option `k` has unknown type `float`/);
    expect(reject([{ key: 'token', type: 'secret-ref' }])[0]).toMatch(/`token`.*secret-ref/);
    expect(reject([{ key: 'k', type: 'duration', default: '1h30m' }])[0]).toMatch(
      /`k` has an invalid `default`/,
    );
    expect(reject([{ key: 'k', type: 'int', default: 'many' }])[0]).toMatch(/invalid `default`/);
    expect(reject([{ key: 'k', type: 'enum' }])[0]).toMatch(/no `enum` values/);
    expect(reject([{ key: 'k', type: 'json', schema: { type: 'array' }, default: {} }])[0]).toMatch(
      /invalid `default`/,
    );
    expect(reject([{ key: 'k', type: 'json', schema: { type: 7 } }])[0]).toMatch(
      /invalid `schema`/,
    );
    expect(
      reject([
        { key: 'k', type: 'string' },
        { key: 'k', type: 'int' },
      ])[0],
    ).toMatch(/declared twice/);
    expect(reject({ k: 'string' })[0]).toMatch(/must be an array/);
    // The fixture and the promotion monitor install.
    expect(planInstall(host, MANIFEST).pluginId).toBe(PLUGIN);
  });

  it('values are checked and normalized as the Rust side checks them', () => {
    const { decls, errors } = parseOptionDecls(PLUGIN, MANIFEST);
    expect(errors).toEqual([]);
    const byKey = (k: string) => decls.find(d => d.key === k)!;
    expect(checkOptionValue(byKey('limit'), '42')).toEqual({ ok: true, value: 42 });
    expect(checkOptionValue(byKey('limit'), 1.5).ok).toBe(false);
    expect(checkOptionValue(byKey('interval'), '45')).toEqual({ ok: true, value: '45' });
    expect(checkOptionValue(byKey('interval'), 300).ok).toBe(false);
    // A json value stored as a string (as `--set` stores it) is parsed.
    expect(checkOptionValue(byKey('campaigns'), JSON.stringify(CAMPAIGNS))).toEqual({
      ok: true,
      value: CAMPAIGNS,
    });
    for (const ok of ['45s', '30m', '2h', '1d', '90', '0', '  15m  ']) {
      expect(isConfigDuration(ok), ok).toBe(true);
    }
    for (const bad of ['', '1h30m', '1.5h', '30 m', 'm', '-5m', '99999999999999999999d']) {
      expect(isConfigDuration(bad), bad).toBe(false);
    }
    // Resolution drops undeclared keys and copies values, so a plugin never
    // shares (or mutates) the host's objects.
    const configured = { campaigns: { s: ['a/b'] }, stray: 1 };
    const { options } = resolvePluginOptions(PLUGIN, decls, configured, 'tenant:t1');
    expect(Object.hasOwn(options, 'stray')).toBe(false);
    expect(options['campaigns']).not.toBe(configured.campaigns);
    expect(Object.isFrozen(options['campaigns'])).toBe(true);
  });

  it('a schema with an $id parses again from a fresh manifest object', () => {
    // The same manifest is parsed once per install and once per worker spawn
    // (one per tenant), each time from a new object; a schema `$id` must not
    // make the second parse fail, nor leak between plugins.
    const manifest = () => ({
      id: 'ided',
      version: '0.1.0',
      options: [
        {
          key: 'map',
          type: 'json',
          schema: { $id: 'https://example.invalid/map', type: 'object' },
          default: {},
        },
      ],
    });
    for (let i = 0; i < 3; i++) {
      expect(parseOptionDecls('ided', manifest()).errors, `parse #${i}`).toEqual([]);
    }
    expect(planInstall(hostContractV1(), manifest()).pluginId).toBe('ided');
  });

  it("a catastrophic pattern runs in linear time over a tenant's value", () => {
    // `^(a+)+$` backtracks exponentially in a `RegExp` on "aaa…a!": 2^30 paths
    // here, many seconds on the host's main thread (it would stall every
    // tenant). The host's linear-time engine answers at once.
    const manifest = {
      id: 'redos',
      version: '0.1.0',
      options: [
        {
          key: 'names',
          type: 'json',
          schema: { type: 'array', items: { type: 'string', pattern: '^(a+)+$' } },
          default: ['a'],
        },
      ],
    };
    expect(planInstall(hostContractV1(), manifest).pluginId).toBe('redos');
    const { decls, errors } = parseOptionDecls('redos', manifest);
    expect(errors).toEqual([]);
    const evil = `${'a'.repeat(30)}!`;
    // Vacuity guard: the pattern really is the catastrophic shape (the engine
    // matches what RegExp would, on inputs RegExp answers quickly).
    expect(checkOptionValue(decls[0]!, ['aaaa'])).toEqual({ ok: true, value: ['aaaa'] });
    expect(checkOptionValue(decls[0]!, ['aa!']).ok).toBe(false);
    const started = performance.now();
    const { options, diagnostics } = resolvePluginOptions(
      'redos',
      decls,
      { names: [evil] },
      'tenant:t1',
    );
    const elapsedMs = performance.now() - started;
    expect(options['names']).toEqual(['a']);
    expect(diagnostics.map(d => d.code)).toEqual([PLUGIN_OPTION_INVALID]);
    // Generous for a loaded host; the backtracking engine takes far longer.
    expect(elapsedMs).toBeLessThan(2_000);
  });

  it('install refuses a pattern only a backtracking engine runs', () => {
    const host = hostContractV1();
    for (const pattern of ['^(a)\\1$', '^(?=a)a$', '^(?!b)a$', '(?<=a)b']) {
      const manifest = {
        id: 'backtracking',
        version: '0.1.0',
        options: [{ key: 'k', type: 'json', schema: { type: 'string', pattern } }],
      };
      expect(() => planInstall(host, manifest), pattern).toThrow(InstallRejected);
      expect(parseOptionDecls('backtracking', manifest).errors[0], pattern).toMatch(
        /option `k` has an invalid `schema`/,
      );
    }
    // The same holds for patternProperties keys; a plain pattern installs.
    const keyed = {
      id: 'keys',
      version: '0.1.0',
      options: [
        {
          key: 'k',
          type: 'json',
          schema: { type: 'object', patternProperties: { '^(x)\\1': {} } },
        },
      ],
    };
    expect(() => planInstall(host, keyed)).toThrow(InstallRejected);
    const plain = {
      id: 'plain',
      version: '0.1.0',
      options: [
        { key: 'k', type: 'json', schema: { type: 'string', pattern: '^[a-z]+\\/\\d{2,4}$' } },
      ],
    };
    expect(planInstall(host, plain).pluginId).toBe('plain');
    const { decls } = parseOptionDecls('plain', plain);
    expect(checkOptionValue(decls[0]!, 'abc/123').ok).toBe(true);
    expect(checkOptionValue(decls[0]!, 'abc/1').ok).toBe(false);
    // Two patterns in one schema are each their own (the engine's patterns
    // must not share one compiled entry).
    const two = parseOptionDecls('two', {
      id: 'two',
      version: '0.1.0',
      options: [
        {
          key: 'k',
          type: 'json',
          schema: {
            type: 'object',
            properties: { a: { pattern: '^a+$' }, b: { pattern: '^b+$' } },
          },
        },
      ],
    }).decls[0]!;
    expect(checkOptionValue(two, { a: 'aa', b: 'bb' }).ok).toBe(true);
    expect(checkOptionValue(two, { a: 'aa', b: 'aa' }).ok).toBe(false);
    expect(checkOptionValue(two, { a: 'bb', b: 'bb' }).ok).toBe(false);
  });

  it('the plugin/options and hello_options goldens validate', () => {
    for (const name of ['plugin_options', 'hello_options']) {
      const golden = loadGolden(name) as { method: string; params: Record<string, unknown> };
      expect(validateMessage(golden).valid, name).toBe(true);
    }
    const hello = loadGolden('hello_options') as {
      params: { plugins: Record<string, unknown>[] };
    };
    const manifest = hello.params.plugins[0]!;
    expect(parseOptionDecls('promotion-monitor', manifest).errors).toEqual([]);
  });
});
