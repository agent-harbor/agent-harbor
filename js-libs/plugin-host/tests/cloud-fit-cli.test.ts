// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * CFM-M4 "cloud-fit CLI writes spool records the plugin accepts"
 * (milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org;
 * specs/Workspace-Cloud-Fit-Monitor.md § CLI).
 *
 * The CLI's `main` against a real temporary Git repository, a real temporary
 * state root and, for `measure`, the host's real user systemd (a transient
 * scope and its cgroup). Every spooled file is parsed back with the plugin's
 * own `parseSpool`, so what the CLI writes is what the worker accepts.
 *
 * Mocks: `harvest-runquota` reads RunQuota rows from a synthetic NDJSON file
 * (`--from`) instead of a running `runquotad`: a test cannot create history
 * in the host's observation store, and the rows' format is what
 * `runquota stats export` prints. Its own invocation of `runquota` is checked
 * with a recorded process runner (exit status 3, "no rows").
 */

import { spawnSync } from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  httpsOrigin,
  main,
  parseBytes,
  userScopesAvailable,
} from '../plugins/cloud-fit-monitor/cli.mjs';
import { parseSpool, type MeasurementRecord } from '../plugins/cloud-fit-monitor/records.mjs';
import { spoolDirFor } from '../plugins/cloud-fit-monitor/spool.mjs';
import { storageDirPath } from '../src/plugin-storage.js';

vi.setConfig({ testTimeout: 120_000 });

const FIXTURES = fileURLToPath(new URL('./fixtures/cloud-fit-monitor/', import.meta.url));
const cleanups: (() => void)[] = [];
afterEach(() => {
  for (const c of cleanups.splice(0)) c();
});

function temp(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

/** A real Git repository with one commit and the given origin. */
function gitRepo(name: string, origin?: string): { dir: string; commit: string } {
  const dir = join(temp('ah-cfm-git-'), name);
  mkdirSync(dir);
  const git = (...args: string[]) => {
    const r = spawnSync('git', ['-C', dir, ...args], {
      encoding: 'utf8',
      env: {
        ...process.env,
        GIT_AUTHOR_NAME: 't',
        GIT_AUTHOR_EMAIL: 't@example.com',
        GIT_COMMITTER_NAME: 't',
        GIT_COMMITTER_EMAIL: 't@example.com',
      },
    });
    expect(r.status, r.stderr).toBe(0);
    return r.stdout.trim();
  };
  git('init', '-q', '-b', 'main');
  writeFileSync(join(dir, 'README'), 'x');
  git('add', 'README');
  git('commit', '-q', '-m', 'init');
  if (origin) git('remote', 'add', 'origin', origin);
  return { dir, commit: git('rev-parse', 'HEAD') };
}

/** Run the CLI with a state root; returns the exit code, its output, and every spooled record. */
async function cli(args: string[], root: string, extra: { stdin?: string } = {}) {
  const out: string[] = [];
  const err: string[] = [];
  const code = await main([...args, '--state-dir', root, '--tenant', 't1'], {
    env: {},
    out: l => out.push(l),
    err: l => err.push(l),
    ...(extra.stdin !== undefined ? { stdin: () => extra.stdin! } : {}),
  });
  const spool = spoolDirFor(root, 't1');
  const files = existsSync(spool) ? readdirSync(spool).filter(n => !n.startsWith('.')) : [];
  const records: MeasurementRecord[] = [];
  const rejected: unknown[] = [];
  for (const f of files) {
    const parsed = parseSpool(readFileSync(join(spool, f), 'utf8'), Date.now());
    records.push(...parsed.records);
    rejected.push(...parsed.rejected);
  }
  return { code, out, err, files, records, rejected };
}

describe('the spool path and the arguments', () => {
  it('writes where the host gives the plugin its storage directory', async () => {
    const root = temp('ah-cfm-root-');
    const r = await cli(['path'], root);
    expect(r.code).toBe(0);
    // The CLI's path is the host's storage directory of this plugin, plus incoming/.
    expect(r.out).toEqual([join(storageDirPath(root, 't1', 'cloud-fit-monitor'), 'incoming')]);
  });

  it('parses byte counts and turns origins into https URLs without credentials', () => {
    expect(parseBytes('512')).toBe(512);
    expect(parseBytes('4GiB')).toBe(4 * 2 ** 30);
    expect(parseBytes('1.5 g')).toBe(1.5 * 2 ** 30);
    expect(() => parseBytes('12 parsecs')).toThrow();
    expect(httpsOrigin('https://user:token@github.com/acme/widget.git')).toBe(
      'https://github.com/acme/widget',
    );
    expect(httpsOrigin('git@github.com:acme/widget.git')).toBe('https://github.com/acme/widget');
    expect(httpsOrigin('ssh://git@example.org/acme/widget')).toBe(
      'https://example.org/acme/widget',
    );
    expect(httpsOrigin('/srv/git/widget.git')).toBeUndefined();
    expect(httpsOrigin('http://example.org/widget')).toBeUndefined();
  });
});

describe('record', () => {
  it('reads repo, https url (credentials removed), commit and branch from a real checkout', async () => {
    const root = temp('ah-cfm-root-');
    const repo = gitRepo('widget', 'https://user:secret@github.com/acme/widget.git');
    const r = await cli(
      [
        'record',
        '--checkout',
        repo.dir,
        '--figure',
        'bundle.nixUnpacked=4GiB',
        '--figure',
        'memory.testPeak=900MiB',
        '--measured-at',
        '2026-12-15T10:00:00Z',
      ],
      root,
    );
    expect(r.code, r.err.join('\n')).toBe(0);
    // The vacuity guard: one file, one record, read back with the worker's parser.
    expect(r.files).toHaveLength(1);
    expect(r.rejected).toEqual([]);
    expect(r.records).toEqual([
      expect.objectContaining({
        repo: 'widget',
        url: 'https://github.com/acme/widget',
        branch: 'main',
        commit: repo.commit,
        provenance: 'manual',
        measuredAt: Date.parse('2026-12-15T10:00:00Z'),
        figures: { 'bundle.nixUnpacked': 4 * 2 ** 30, 'memory.testPeak': 900 * 2 ** 20 },
      }),
    ]);
    expect(JSON.stringify(r.records)).not.toContain('secret');
  });

  it('refuses before writing anything: no figure, an unknown figure, no repository', async () => {
    const root = temp('ah-cfm-root-');
    const repo = gitRepo('widget', '/srv/git/widget.git');
    for (const args of [
      ['record', '--checkout', repo.dir],
      ['record', '--checkout', repo.dir, '--figure', 'disk.everything=1'],
      ['record', '--figure', 'disk.clean=1'],
    ]) {
      const r = await cli(args, root);
      expect(r.code, args.join(' ')).toBe(2);
      expect(r.files, args.join(' ')).toEqual([]);
    }
    // A local-path origin is not recorded as a URL.
    const ok = await cli(['record', '--checkout', repo.dir, '--figure', 'disk.clean=1'], root);
    expect(ok.records[0]).not.toHaveProperty('url');
  });

  it('makes each file appear whole: no temporary file is left, none is read half-written', async () => {
    const root = temp('ah-cfm-root-');
    const repo = gitRepo('widget');
    await Promise.all(
      Array.from({ length: 20 }, (_, i) =>
        cli(['record', '--checkout', repo.dir, '--figure', `disk.clean=${i + 1}`], root),
      ),
    );
    const spool = spoolDirFor(root, 't1');
    const names = readdirSync(spool);
    expect(names.filter(n => n.startsWith('.'))).toEqual([]);
    expect(names).toHaveLength(20);
    for (const n of names)
      expect(parseSpool(readFileSync(join(spool, n), 'utf8'), Date.now()).records).toHaveLength(1);
  });
});

describe('import-baseline and ingest-metrics', () => {
  it('writes one record per usable baseline repository, URLs resolved from local checkouts', async () => {
    const root = temp('ah-cfm-root-');
    // A workspace whose `main/beta-lib` checkout has an origin.
    const ws = temp('ah-cfm-ws-');
    const main = join(ws, 'main');
    mkdirSync(main);
    const beta = gitRepo('beta-lib', 'git@github.com:example/beta-lib.git');
    spawnSync('mv', [beta.dir, join(main, 'beta-lib')]);
    const doc = JSON.parse(readFileSync(`${FIXTURES}baseline-synthetic.json`, 'utf8'));
    for (const r of doc.repos) if (r.workspace === '/work/main') r.workspace = main;
    const file = join(temp('ah-cfm-doc-'), 'baseline.json');
    writeFileSync(file, JSON.stringify(doc));
    const r = await cli(['import-baseline', file, '--resolve-urls'], root);
    expect(r.code, r.err.join('\n')).toBe(0);
    expect(r.records.map(x => `${x.scope}:${x.repo}`)).toEqual([
      'main:alpha-service',
      'main:beta-lib',
      'main:gamma-app',
      'other:alpha-service',
    ]);
    expect(r.records.find(x => x.repo === 'beta-lib')!.url).toBe(
      'https://github.com/example/beta-lib',
    );
    expect(r.err).toEqual(['skipped repos[4]: repo is missing or not allowed']);
  });

  it('turns cloud-fit metrics lines into records and reports the rest', async () => {
    const root = temp('ah-cfm-root-');
    const dir = temp('ah-cfm-metrics-');
    writeFileSync(join(dir, 'cloud-fit.jsonl'), readFileSync(`${FIXTURES}metrics.jsonl`, 'utf8'));
    writeFileSync(join(dir, 'other.txt'), 'not read');
    const r = await cli(['ingest-metrics', dir, '--provenance', 'passive-bundle'], root);
    expect(r.code).toBe(0);
    // The flag sets the provenance of lines without their own; the third line keeps its own.
    expect(r.records.map(x => [x.repo, x.provenance, Object.keys(x.figures).sort()])).toEqual([
      [
        'zeta-tool',
        'passive-bundle',
        ['bundle.nixUnpacked', 'bundle.restorePeak', 'memory.testPeak'],
      ],
    ]);
    expect(r.err).toHaveLength(2);
    const none = await cli(['ingest-metrics', join(dir, 'other.txt')], temp('ah-cfm-root-'));
    expect(none.code).toBe(1);
  });
});

describe('harvest-runquota', () => {
  it('takes the newest clean commit and its largest peak, as passive-runquota', async () => {
    const root = temp('ah-cfm-root-');
    const repo = gitRepo('zeta-tool', 'https://github.com/example/zeta-tool');
    const r = await cli(
      [
        'harvest-runquota',
        '--checkout',
        repo.dir,
        '--key',
        'build/zeta',
        '--phase',
        'build',
        '--from',
        `${FIXTURES}runquota-export.ndjson`,
      ],
      root,
    );
    expect(r.code, r.err.join('\n')).toBe(0);
    // The OOM-killed newest row is skipped; commit 8888… peaked at 980 MiB.
    expect(r.records).toEqual([
      expect.objectContaining({
        repo: 'zeta-tool',
        commit: '8'.repeat(40),
        provenance: 'passive-runquota',
        figures: { 'memory.buildPeak': 980 * 2 ** 20 },
        measuredAt: 1765792000000 + 1000,
      }),
    ]);
  });

  it('writes nothing when RunQuota has no rows, and fails when the instrument is off', async () => {
    const repo = gitRepo('zeta-tool');
    const calls: string[][] = [];
    const run = (status: number, stderr: string) =>
      ((cmd: string, args: string[], opts: unknown) => {
        if (cmd !== 'runquota') return spawnSync(cmd, args, opts as never);
        calls.push(args);
        return { status, stdout: '', stderr, signal: null, pid: 0, output: [], error: undefined };
      }) as unknown as typeof spawnSync;
    for (const [status, code] of [
      [3, 1],
      [4, 2],
    ] as const) {
      const root = temp('ah-cfm-root-');
      const err: string[] = [];
      const exit = await main(
        ['harvest-runquota', '--checkout', repo.dir, '--key', 'k', '--state-dir', root],
        {
          env: {},
          out: () => {},
          err: l => err.push(l),
          run: run(status, status === 3 ? 'status: no-data' : 'status: capture-off'),
        },
      );
      expect(exit, `runquota exit ${status}`).toBe(code);
      expect(existsSync(spoolDirFor(root, 't1'))).toBe(false);
      expect(err.join('\n')).toMatch(status === 3 ? /no rows/ : /capture-off/);
    }
    expect(calls[0]).toEqual(['stats', 'export', 'k', '--limit', '600']);
  });
});

describe('measure', () => {
  const scopes = userScopesAvailable();

  it.runIf(scopes)(
    'records build and test memory and disk growth from a real capped scope',
    async () => {
      const root = temp('ah-cfm-root-');
      const repo = gitRepo('widget');
      // The build writes 5 MB into the checkout; the test holds 200 MiB of memory.
      const r = await cli(
        [
          'measure',
          '--checkout',
          repo.dir,
          '--build',
          'head -c 5000000 /dev/zero > out.bin',
          '--test',
          `${process.execPath} -e "const b=Buffer.alloc(200*1024*1024,1); setTimeout(()=>b.length, 1500)"`,
          '--memory-max',
          '2GiB',
        ],
        root,
      );
      expect(r.code, r.err.join('\n')).toBe(0);
      const rec = r.records[0]!;
      expect(rec).toMatchObject({
        repo: 'widget',
        provenance: 'manual',
        status: { buildOk: true, testsRan: true, testsPassed: true },
      });
      expect(rec.figures['disk.clean']).toBeGreaterThanOrEqual(5_000_000);
      expect(rec.figures['memory.testPeak']).toBeGreaterThanOrEqual(200 * 2 ** 20);
      expect(rec.figures['memory.testPeak']).toBeLessThan(2 * 2 ** 30);
    },
  );

  it.runIf(scopes)('a test killed by the memory cap did not run to a verdict', async () => {
    const root = temp('ah-cfm-root-');
    const repo = gitRepo('widget');
    const r = await cli(
      [
        'measure',
        '--checkout',
        repo.dir,
        '--build',
        'true',
        '--test',
        `${process.execPath} -e "const a=[]; for(;;) a.push(Buffer.alloc(16*1024*1024,1))"`,
        '--memory-max',
        '256MiB',
      ],
      root,
    );
    expect(r.code).toBe(0);
    expect(r.records[0]!.status).toMatchObject({
      buildOk: true,
      testsRan: false,
      testsPassed: false,
    });
  });

  it('refuses without a user systemd and writes nothing', async () => {
    const root = temp('ah-cfm-root-');
    const repo = gitRepo('widget');
    const noSystemd = ((cmd: string, args: string[], opts: unknown) =>
      cmd === 'systemd-run'
        ? {
            status: 1,
            stdout: '',
            stderr: 'Failed to connect to bus',
            signal: null,
            pid: 0,
            output: [],
            error: undefined,
          }
        : spawnSync(cmd, args, opts as never)) as unknown as typeof spawnSync;
    const err: string[] = [];
    const exit = await main(
      ['measure', '--checkout', repo.dir, '--build', 'true', '--state-dir', root],
      {
        env: {},
        out: () => {},
        err: l => err.push(l),
        run: noSystemd,
      },
    );
    expect(exit).toBe(2);
    expect(err.join('')).toMatch(/user systemd/);
    expect(existsSync(spoolDirFor(root, 't1'))).toBe(false);
  });
});
