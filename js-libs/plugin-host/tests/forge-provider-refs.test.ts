// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * `forge.provider@1.1` (specs/Forge-CI-Provider-Contracts.md § "Refs,
 * comparisons and pull request checks (1.1)"; the operator's decision (2) of
 * 2026-11-22, PMON-M4): the conformance of the four optional methods, and that
 * a 1.0 provider without them still conforms.
 *
 * - The conformance kit ({@link refsConformance}) checks a provider through
 *   the same `invoke(method, args)` the broker uses: when `capabilities.refs`
 *   is set, `getBranches` answers one tip or `null` per name and
 *   `listBranches` is a real **prefix** match (a decoy branch that only
 *   contains the prefix, as GitHub's substring `refs(query:)` would return
 *   it, is left out) and honours `first`; when `compare` is set,
 *   `compareRefs` answers `{ aheadBy, behindBy }` or `null` for a missing
 *   ref; when `prChecks` is set, `listPullRequestHeads` answers at most
 *   `last` pull requests, newest first, each with its head's checks; every
 *   answer validates against the shared model schema (T0). With a flag
 *   absent, nothing of that method is required.
 * - It passes for the recorded `core:github` (`src/core-services.ts`) over the
 *   2026-11-04 capture with the decoy added, and fails for a provider that
 *   keeps the substring match (negative control).
 * - The X9c reference `github` and `gitlab` providers (1.0, no new flags)
 *   still conform, and their 1.0 answers still validate.
 * - The recorded `core:github`'s answers for the monitor's four calls on all
 *   99 captured repositories equal the shared golden
 *   (`fixtures/promotion-monitor/core-github-2026-11-04.json`), which the
 *   server's provider is held to as well
 *   (`crates/ah-rest-server/tests/plugin_core_forge.rs`), so the two
 *   normalizations of the same GraphQL fields cannot drift apart.
 *   `BLESS_GOLDENS=1` rewrites the golden.
 */

import { appendFileSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import _Ajv2020 from 'ajv/dist/2020.js';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  CORE_GITHUB_ID,
  type CapturedRepo,
  type CoreServiceSource,
  loadCapture,
  recordedCoreGithub,
} from '../src/core-services.js';
import { replayTransport } from './fixtures/plugins-live-x9c/github/http.mjs';
import { createProvider as createGithub } from './fixtures/plugins-live-x9c/github/index.mjs';
import { createProvider as createGitlab } from './fixtures/plugins-live-x9c/gitlab/index.mjs';

const Ajv2020 = _Ajv2020 as unknown as typeof _Ajv2020.default;

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-forge-refs-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  writeFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

// ---- fixtures ---------------------------------------------------------------

const FIXTURES = fileURLToPath(new URL('./fixtures/promotion-monitor', import.meta.url));
const INDEX_FILE = join(FIXTURES, 'captured-2026-11-04/index.json');
const GOLDEN_FILE = join(FIXTURES, 'core-github-2026-11-04.json');
const X9C = fileURLToPath(new URL('./fixtures/plugins-live-x9c', import.meta.url));
const SCHEMA = JSON.parse(readFileSync(join(X9C, 'forge-ci-model.schema.json'), 'utf8'));

const VALIDATORS = new Map<string, (item: unknown) => string[]>();

function validatorFor(type: string): (item: unknown) => string[] {
  const known = VALIDATORS.get(type);
  if (known) return known;
  const ajv = new Ajv2020({ allErrors: true, strict: false });
  const validate = ajv.compile({ $ref: `#/$defs/${type}`, $defs: SCHEMA.$defs });
  const check = (item: unknown): string[] =>
    (validate(item) as boolean)
      ? []
      : (validate.errors ?? []).map(e => `${e.instancePath || '(root)'} ${e.message}`);
  VALIDATORS.set(type, check);
  return check;
}

/** A provider as the broker reaches it. */
type Invoke = (method: string, args: Record<string, unknown>) => Promise<any>;

/** `invoke` over a core service source, rejecting with the code like the worker API. */
function invokeOf(source: CoreServiceSource): Invoke {
  return async (method, args) => {
    const answer = await source({
      pluginId: 'conformance',
      tenant: 't1',
      provider: CORE_GITHUB_ID,
      interface: 'forge.provider@1.1',
      method,
      args,
    });
    if (answer.ok) return answer.value;
    throw Object.assign(new Error(answer.error), { code: answer.code });
  };
}

/** What the kit asks a provider about: one repository and its refs. */
interface Probe {
  repo: { provider: string; owner: string; name: string };
  /** A branch that exists, and one that does not. */
  existing: string;
  missing: string;
  /** A prefix with at least two matching branches, and a decoy name that contains it but does not start with it. */
  prefix: string;
  decoy: string;
  compareTo: string;
  /** Two refs whose comparison is known. */
  compare: { base: string; head: string; aheadBy: number; behindBy: number };
  prBase: string;
}

/**
 * The `forge.provider@1.1` conformance kit. Returns the failures (empty when
 * the provider conforms). Flags absent: nothing of the 1.1 methods is asked.
 */
async function refsConformance(invoke: Invoke, probe: Probe): Promise<string[]> {
  const failures: string[] = [];
  const check = (ok: boolean, what: string) => {
    if (!ok) failures.push(what);
  };
  const valid = (type: string, item: unknown, what: string) => {
    for (const e of validatorFor(type)(item)) failures.push(`${what}: ${type} ${e}`);
  };
  const caps = (await invoke('capabilities', {}))?.value;
  valid('ForgeCapabilities', caps, 'capabilities');
  const { repo } = probe;
  if (caps?.refs === true) {
    const tips = await invoke('getBranches', { repo, names: [probe.existing, probe.missing] });
    check(Array.isArray(tips?.items) && tips.items.length === 2, 'getBranches: one entry per name');
    check(tips?.items?.[0]?.name === probe.existing, 'getBranches: the existing branch first');
    if (tips?.items?.[0]) valid('BranchTip', tips.items[0], 'getBranches');
    check(tips?.items?.[1] === null, 'getBranches: null for a branch that does not exist');

    const all = await invoke('listBranches', {
      repo,
      prefix: probe.prefix,
      first: 100,
      compareTo: probe.compareTo,
    });
    const names: string[] = (all?.items ?? []).map((b: any) => b.name);
    log(`listBranches ${probe.prefix}: ${names.join(' ')}`);
    check(names.length >= 2, 'listBranches: the probe has two branches under the prefix');
    check(
      names.every(n => n.startsWith(probe.prefix)),
      'listBranches: every name starts with the prefix',
    );
    check(
      !names.includes(probe.decoy),
      'listBranches: a name that only contains the prefix is left out',
    );
    for (const b of all?.items ?? []) {
      valid('Branch', b, 'listBranches');
      check(typeof b.aheadBy === 'number', `listBranches: ${b.name} has aheadBy against compareTo`);
    }
    const one = await invoke('listBranches', { repo, prefix: probe.prefix, first: 1 });
    check(
      one?.items?.length === 1 && one?.truncated === true,
      'listBranches: first 1 is truncated',
    );
    check(one?.items?.[0]?.aheadBy === undefined, 'listBranches: no aheadBy without compareTo');
  }
  if (caps?.compare === true) {
    const { base, head } = probe.compare;
    const cmp = await invoke('compareRefs', { repo, base, head });
    valid('RefComparison', cmp, 'compareRefs');
    check(
      cmp?.aheadBy === probe.compare.aheadBy && cmp?.behindBy === probe.compare.behindBy,
      `compareRefs: ${base}...${head} is ${probe.compare.aheadBy}/${probe.compare.behindBy}`,
    );
    const gone = await invoke('compareRefs', { repo, base, head: probe.missing });
    check(gone === null, 'compareRefs: null when a ref does not exist');
  }
  if (caps?.prChecks === true) {
    const prs = await invoke('listPullRequestHeads', { repo, base: probe.prBase, last: 3 });
    const items: any[] = prs?.items ?? [];
    check(items.length >= 1 && items.length <= 3, 'listPullRequestHeads: 1 to `last` items');
    for (const pr of items) valid('PullRequestHead', pr, 'listPullRequestHeads');
    check(
      items.every((pr, i) => i === 0 || items[i - 1].number > pr.number),
      'listPullRequestHeads: newest first',
    );
    check(
      items.some(pr => pr.head && 'checks' in pr.head),
      'listPullRequestHeads: a head carries its checks',
    );
  }
  for (const f of failures) log(`FAIL ${f}`);
  return failures;
}

/** The capture with a decoy branch added to one repository (a synthetic edit). */
function captureWithDecoy(): { repos: Map<string, CapturedRepo>; probe: Probe } {
  const repos = loadCapture(INDEX_FILE);
  // nixos-modules has two unlanded stabilisation branches (anomaly-several-open)
  // and open pull requests into dev.
  const key = 'metacraft-labs/nixos-modules';
  const hit = structuredClone(repos.get(key)!);
  const decoy = 'backup/agents-to-dev-2026-11-03';
  const first = hit.node.a2d.nodes[0];
  hit.node.a2d.nodes.push({ ...structuredClone(first), name: decoy });
  repos.set(key, hit);
  const cmp = hit.node.dev.compare;
  return {
    repos,
    probe: {
      repo: { provider: 'github', owner: 'metacraft-labs', name: 'nixos-modules' },
      existing: 'agents',
      missing: 'no-such-branch',
      prefix: 'agents-to-dev-',
      decoy,
      compareTo: 'dev',
      compare: { base: 'dev', head: 'agents', aheadBy: cmp.aheadBy, behindBy: cmp.behindBy },
      prBase: 'dev',
    },
  };
}

describe('forge.provider@1.1 conformance', () => {
  it('the recorded core:github conforms: prefix match, compare and pull request checks', async () => {
    const { repos, probe } = captureWithDecoy();
    // The decoy is really in the recorded listing: a substring match keeps it.
    expect(
      repos.get('metacraft-labs/nixos-modules')!.node.a2d.nodes.map((b: any) => b.name),
    ).toContain(probe.decoy);
    // The recording answers `not recorded` for refs it lacks; the kit's
    // missing-ref probes are answered as the server does for a missing ref.
    const source = recordedCoreGithub(repos);
    const invoke: Invoke = async (method, args) => {
      if (method === 'getBranches') {
        const names = args['names'] as string[];
        const known = await invokeOf(source)(method, {
          ...args,
          names: names.filter(n => n === 'agents'),
        });
        return { items: names.map(n => (n === 'agents' ? known.items[0] : null)) };
      }
      if (method === 'compareRefs' && args['head'] === probe.missing) return null;
      return invokeOf(source)(method, args);
    };
    expect(await refsConformance(invoke, probe)).toEqual([]);
  });

  it('a provider that keeps GitHub substring matches fails the kit', async () => {
    const { repos, probe } = captureWithDecoy();
    const source = recordedCoreGithub(repos);
    const substring: Invoke = async (method, args) => {
      if (method === 'listBranches') {
        // The defect promotion-status has: every name GitHub's query returned.
        const node = repos.get('metacraft-labs/nixos-modules')!.node;
        return {
          items: node.a2d.nodes.map((b: any) => ({
            name: b.name,
            sha: b.target.oid,
            aheadBy: b.toDev.behindBy,
          })),
        };
      }
      if (method === 'getBranches') {
        return { items: [{ name: 'agents', sha: 'a'.repeat(40) }, null] };
      }
      if (method === 'compareRefs' && args['head'] === probe.missing) return null;
      return invokeOf(source)(method, args);
    };
    const failures = await refsConformance(substring, probe);
    expect(failures).toContain('listBranches: a name that only contains the prefix is left out');
    expect(failures).toContain('listBranches: every name starts with the prefix');
  });

  it('the X9c github and gitlab providers (1.0, no new flags) still conform', async () => {
    const recordings = (name: string) =>
      JSON.parse(readFileSync(join(X9C, 'recordings', `${name}.json`), 'utf8'));
    const github = createGithub({
      transport: replayTransport(recordings('github')),
      token: 'ghp_x',
      baseUrl: 'https://api.github.com',
    });
    const gitlab = createGitlab({
      transport: replayTransport(recordings('gitlab')),
      token: 'glpat_x',
      baseUrl: 'https://gitlab.com/api/v4',
    });
    for (const [name, provider] of [
      ['github', github],
      ['gitlab', gitlab],
    ] as const) {
      const caps = provider.capabilities();
      // None of the 1.1 flags: their methods are absent, which conforms.
      expect(caps.refs ?? false, name).toBe(false);
      expect(caps.compare ?? false, name).toBe(false);
      expect(caps.prChecks ?? false, name).toBe(false);
      expect((provider as any).listBranches, name).toBeUndefined();
      const asked: string[] = [];
      const invoke: Invoke = async (method, args) => {
        asked.push(method);
        if (method === 'capabilities') return { value: provider.capabilities() };
        return (provider as any)[method](args);
      };
      const probe = captureWithDecoy().probe;
      expect(await refsConformance(invoke, probe), name).toEqual([]);
      expect(asked, `${name}: only capabilities asked`).toEqual(['capabilities']);
      // Their 1.0 answers still validate against the extended schema.
      const repo = (await provider.listRepositories()).items[0];
      for (const pr of (await provider.listPullRequests({ repo })).items) {
        expect(validatorFor('PullRequest')(pr), name).toEqual([]);
      }
    }
  });
});

// ---- the shared golden --------------------------------------------------------

/** The four calls the promotion monitor makes per repository (`forge-reader.mjs`). */
const MONITOR_CALLS = {
  getBranches: { names: ['agents'] },
  compareRefs: { base: 'dev', head: 'agents' },
  listBranches: { prefix: 'agents-to-dev-', first: 30, compareTo: 'dev' },
  listPullRequestHeads: { base: 'dev', last: 5 },
} as const;

describe('the recorded core:github and the server provider share one golden', () => {
  it('answers the monitor calls on the 99 captured repositories as the golden records', async () => {
    const index = JSON.parse(readFileSync(INDEX_FILE, 'utf8')) as {
      batches: { repos: string[] }[];
    };
    const specs = index.batches.flatMap(b => b.repos);
    expect(specs).toHaveLength(99);
    const invoke = invokeOf(recordedCoreGithub(loadCapture(INDEX_FILE)));
    const repos: Record<string, Record<string, unknown>> = {};
    for (const spec of specs) {
      const [owner, name] = spec.includes('/') ? spec.split('/') : ['metacraft-labs', spec];
      const repo = { provider: 'github', owner, name };
      const answers: Record<string, unknown> = {};
      for (const [method, args] of Object.entries(MONITOR_CALLS)) {
        try {
          answers[method] = await invoke(method, { repo, ...args });
        } catch (err) {
          answers[method] = { error: (err as { code?: string }).code };
        }
      }
      repos[`${owner}/${name}`] = answers;
    }
    const produced = {
      about:
        "What forge.provider@1.1's core:github answers for the promotion monitor's four calls on each repository of the 2026-11-04 capture (captured-2026-11-04/), a failed call as its error code. Written by tests/forge-provider-refs.test.ts with BLESS_GOLDENS=1 from the recorded core:github (src/core-services.ts); crates/ah-rest-server/tests/plugin_core_forge.rs holds the server's provider, replaying the same capture, to it.",
      capture: 'captured-2026-11-04/index.json',
      calls: MONITOR_CALLS,
      repos,
    };
    if (process.env['BLESS_GOLDENS']) {
      writeFileSync(GOLDEN_FILE, `${JSON.stringify(produced, null, 2)}\n`);
    }
    const golden = JSON.parse(readFileSync(GOLDEN_FILE, 'utf8'));
    expect(golden).toEqual(produced);

    // Not vacuous: the golden has every kind of answer, each schema-valid.
    const values = Object.values(repos);
    expect(values.filter(r => (r['compareRefs'] as any)?.error === 'not-found')).toHaveLength(1);
    expect(values.filter(r => r['compareRefs'] === null).length).toBeGreaterThanOrEqual(3);
    let branches = 0;
    let checks = 0;
    for (const r of values) {
      const tips = r['getBranches'] as any;
      if (tips?.items?.[0]) expect(validatorFor('BranchTip')(tips.items[0])).toEqual([]);
      if (r['compareRefs'] && !(r['compareRefs'] as any).error) {
        expect(validatorFor('RefComparison')(r['compareRefs'])).toEqual([]);
      }
      for (const b of (r['listBranches'] as any)?.items ?? []) {
        expect(validatorFor('Branch')(b)).toEqual([]);
        branches += 1;
      }
      for (const pr of (r['listPullRequestHeads'] as any)?.items ?? []) {
        expect(validatorFor('PullRequestHead')(pr)).toEqual([]);
        if (pr.head?.checks) checks += 1;
      }
    }
    log(`branches ${branches}, pull requests with checks ${checks}`);
    expect(branches).toBeGreaterThan(50);
    expect(checks).toBeGreaterThan(10);
  });
});
