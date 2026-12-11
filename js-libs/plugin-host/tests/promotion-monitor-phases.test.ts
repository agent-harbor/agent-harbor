// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * PMON-M1 — the promotion monitor's phase model, and (PMON-M4) its forge
 * reader over `forge.provider@1.1`
 * (milestones/2026-11-04-Promotion-Monitor.milestones.org).
 *
 * The fixtures under `fixtures/promotion-monitor/` are GraphQL responses
 * captured once, on 2026-11-04, from the metacraft-labs repositories of that
 * day's promotion campaign, with the query the reader sends. Each repository's
 * expected phase was computed by dotfiles `bin/promotion-status` `classify`
 * (the reference this plugin ports) with its clock frozen at the capture time,
 * so the expectations do not come from the code under test. Two phases did not
 * occur in the capture; their fixtures are a real repository with one
 * documented field edited (see the fixtures' README.md).
 *
 * The reader is driven through the plugin context's broker over the host's
 * recorded `core:github` (`src/core-services.ts`), which answers from those
 * recorded responses as the server's provider does, so no test touches the
 * network. (Until PMON-M4 the plugin read GitHub's GraphQL API itself; the
 * batching, 502 halving and error tests of that reader moved to the server's
 * provider, `crates/ah-rest-server/tests/plugin_core_forge.rs`.)
 *
 * PMON-M6: the Git-visible half of the facts comes from the Repository State
 * Fetcher through `repositories.read` (`repo-state-reader.mjs`), served here
 * by a recording derived from the same capture
 * (`fixtures/promotion-monitor/repositories-read-2026-11-04.json`), and only
 * pull requests from the recorded `core:github`.
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { appendFileSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  PHASES,
  STALE_HOURS,
  byUrgency,
  classify,
  hoursSince,
  nameDate,
} from '../plugins/promotion-monitor/phases.mjs';
import {
  ForgeReadError,
  createForgeReader,
  factsFrom,
} from '../plugins/promotion-monitor/forge-reader.mjs';
import { collectRows } from '../plugins/promotion-monitor/index.mjs';
import {
  canonicalOf,
  createRepoStateReader,
  gitFactsFrom,
  repoUrl,
} from '../plugins/promotion-monitor/repo-state-reader.mjs';
import { type CoreServiceSource, loadCapture, recordedCoreGithub } from '../src/core-services.js';
import {
  DEV_TIP_PLACEHOLDER,
  RECORDED_REPOSITORY_CALLS,
  type RepositoriesRecording,
  brokeredForge,
  recordedRepositories,
  referencePluginsDir,
  repositoriesReadFromCapture,
} from './helpers.js';

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-promotion-monitor-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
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

// ---- fixtures ---------------------------------------------------------------

const FIXTURES = fileURLToPath(new URL('./fixtures/promotion-monitor', import.meta.url));
const CAPTURED = join(FIXTURES, 'captured-2026-11-04');

interface Expected {
  phase: string;
  stabilisation: string | null;
  pr: number | null;
}
interface BatchEntry {
  file: string;
  capturedAt: string;
  repos: string[];
}
interface Index {
  capturedAt: string;
  batches: BatchEntry[];
  expected: Record<string, Expected>;
}
interface Captured {
  repo: string;
  facts: any;
  errors: any[];
  nowMs: number;
  expected: Expected;
}

function readJson(path: string): any {
  return JSON.parse(readFileSync(path, 'utf8'));
}

const INDEX: Index = readJson(join(CAPTURED, 'index.json'));
const BATCH_TEXT = new Map(
  INDEX.batches.map(b => [b.file, readFileSync(join(CAPTURED, b.file), 'utf8')]),
);

/** Every captured repository with its recorded node, errors, capture time and expectation. */
const CAPTURES: Map<string, Captured> = new Map();
for (const b of INDEX.batches) {
  const body = JSON.parse(BATCH_TEXT.get(b.file)!);
  b.repos.forEach((repo, j) => {
    const alias = `r${j}`;
    CAPTURES.set(repo, {
      repo,
      facts: body.data[alias] ?? null,
      errors: (body.errors ?? []).filter((e: any) => e.path?.[0] === alias),
      nowMs: Date.parse(b.capturedAt),
      expected: INDEX.expected[repo]!,
    });
  });
}

function captured(repo: string): Captured {
  const c = CAPTURES.get(repo);
  if (!c) throw new Error(`no captured fixture for ${repo}`);
  return c;
}

interface Derived {
  repo: string;
  capturedAt: string;
  edit: string;
  derivedFrom: { batch: string; alias: string; repo: string };
  expected: Expected;
  response: { data: { r0: any } };
}
const DERIVED: Derived[] = ['pr-green.json', 'pr-closed-unmerged.json'].map(f =>
  readJson(join(FIXTURES, 'derived', f)),
);

/** promotion-status prints `unknown` / `no-agents-branch` in its phase column. */
function phaseOrReason(row: { phase: string | null; unclassified?: string }): string {
  return row.phase ?? row.unclassified!;
}

const clone = <T>(v: T): T => structuredClone(v);

// ---- the phase model --------------------------------------------------------

describe('promotion-monitor phase model', () => {
  it('each recorded fixture yields its recorded phase', () => {
    const seen = new Set<string>();
    for (const c of CAPTURES.values()) {
      const row = classify(c.repo, c.facts, c.nowMs);
      log(`${c.repo}: ${phaseOrReason(row)} (recorded ${c.expected.phase})`);
      expect(phaseOrReason(row), c.repo).toBe(c.expected.phase);
      expect(row.stabilisation ?? null, c.repo).toBe(c.expected.stabilisation);
      expect(row.pr?.number ?? null, c.repo).toBe(c.expected.pr);
      seen.add(phaseOrReason(row));
    }
    for (const d of DERIVED) {
      // The derived fixture's source is a real capture with one field edited.
      expect(captured(d.derivedFrom.repo).facts).not.toEqual(d.response.data.r0);
      const row = classify(d.repo, d.response.data.r0, Date.parse(d.capturedAt));
      log(`${d.repo} [derived: ${d.edit}]: ${phaseOrReason(row)}`);
      expect(phaseOrReason(row), d.edit).toBe(d.expected.phase);
      expect(row.stabilisation ?? null).toBe(d.expected.stabilisation);
      expect(row.pr?.number ?? null).toBe(d.expected.pr);
      seen.add(phaseOrReason(row));
    }

    // Anti-vacuity: the capture is the whole campaign, and the fixtures cover
    // every phase (plus the two unclassified reasons).
    expect(CAPTURES.size).toBe(99);
    for (const phase of PHASES) expect(seen, `no fixture for ${phase}`).toContain(phase);
    expect(seen).toContain('unknown');
    expect(seen).toContain('no-agents-branch');
  });

  it('a branch cut today from an old agents tip is stabilising, not stale', () => {
    // Real captures: each branch was created on 2026-11-04 from an agents tip
    // committed days earlier.
    for (const repo of [
      'nim-shm-queue',
      'codetracer-vscode-extension',
      'codetracer-ruby-recorder',
    ]) {
      const c = captured(repo);
      const branch = c.facts.a2d.nodes.find((b: any) => b.name === 'agents-to-dev-2026-11-04');
      const tipAge = hoursSince(branch.target.committedDate, c.nowMs);
      const nameAge = hoursSince(nameDate(branch.name), c.nowMs);
      log(`${repo}: tip ${tipAge.toFixed(1)} h, name ${nameAge.toFixed(1)} h`);
      // The premise: the tip alone is older than the threshold, the name is not.
      expect(tipAge).toBeGreaterThan(STALE_HOURS);
      expect(nameAge).toBeLessThan(STALE_HOURS);

      const row = classify(repo, c.facts, c.nowMs);
      expect(row.phase).toBe('stabilising');
      expect(row.stabilisation).toBe('agents-to-dev-2026-11-04');
      expect(row.branches[0].tipAgeHours).toBeCloseTo(nameAge, 6);
    }

    // The same rule makes a branch stale once both dates are old: a real
    // capture whose name date and tip are both weeks old.
    const old = captured('codetracer-agent-evals');
    expect(classify(old.repo, old.facts, old.nowMs).phase).toBe('stale-stabilising');

    // And a branch whose name carries no date falls back to its tip alone.
    const undated = clone(captured('nim-shm-queue'));
    undated.facts.a2d.nodes[0].name = 'agents-to-dev-nightly';
    expect(classify(undated.repo, undated.facts, undated.nowMs).phase).toBe('stale-stabilising');
  });

  it('an open pull request on a branch contained in dev keeps it unlanded', () => {
    // Real capture: io-mon's agents-to-dev-2026-11-04 is contained in dev and
    // its pull request #58 is MERGED, so it has landed and Step 5 is owed.
    const c = captured('io-mon');
    const name = 'agents-to-dev-2026-11-04';
    const branch = c.facts.a2d.nodes.find((b: any) => b.name === name);
    expect(branch.toDev.behindBy).toBe(0);
    const before = classify(c.repo, c.facts, c.nowMs);
    expect(before.phase).toBe('step5-owed');
    expect(before.branches.find((b: any) => b.name === name).landed).toBe(true);

    // The same facts with that pull request still open: the branch is unlanded
    // by the guide's definition even though dev contains its tip.
    const facts = clone(c.facts);
    const pr = facts.prs.nodes.find((p: any) => p.headRefName === name);
    pr.state = 'OPEN';
    const after = classify(c.repo, facts, c.nowMs);
    log(`io-mon with PR #${pr.number} OPEN: ${after.phase}`);
    expect(after.branches.find((b: any) => b.name === name).landed).toBe(false);
    expect(after.stabilisation).toBe(name);
    expect(after.pr.number).toBe(pr.number);
    expect(['pr-pending', 'pr-red', 'pr-green']).toContain(after.phase);
  });

  it('a repository with agents == dev is in-sync with no branch listed', () => {
    for (const repo of [
      'codetracer-native-test-programs',
      'codetracer-test-mirror',
      'nim-faststreams',
    ]) {
      const c = captured(repo);
      expect(c.facts.dev.compare).toEqual({ aheadBy: 0, behindBy: 0 });
      const row = classify(repo, c.facts, c.nowMs);
      log(`${repo}: ${row.phase} branches=${row.branches.length}`);
      expect(row.phase).toBe('in-sync');
      expect(row.branches).toEqual([]);
      expect(row.stabilisation).toBeNull();
      expect(row.pr).toBeNull();
    }
  });

  it('the newest of several pull requests from one branch is its pull request', () => {
    // promotion-status keeps the OLDEST (a dict over a newest-first list).
    // metacraft-github-actions really has four pull requests from one head;
    // reuse its nodes with that head renamed to an unlanded branch.
    const c = clone(captured('metacraft-github-actions'));
    const head = 'agents-to-dev-2026-10-29';
    const prs = c.facts.prs.nodes.filter((p: any) => p.headRefName === head);
    expect(prs.length).toBeGreaterThan(1);
    prs[0].state = 'OPEN';
    for (const p of prs.slice(1)) p.state = 'CLOSED';
    c.facts.a2d.nodes.push({
      name: head,
      target: { oid: 'f'.repeat(40), committedDate: '2026-10-29T00:00:00Z' },
      toDev: { behindBy: 1 },
    });
    const row = classify(c.repo, c.facts, c.nowMs);
    log(`${c.repo}: ${row.phase} pr #${row.pr?.number}`);
    expect(row.pr.number).toBe(prs[0].number);
    expect(row.phase).not.toBe('pr-closed-unmerged');
  });

  it('reads dates in branch names as the guide writes them', () => {
    expect(nameDate('agents-to-dev-2026-11-04')).toBe('2026-11-04T00:00:00Z');
    expect(nameDate('agents-to-dev-2026-11-04-nix-diff')).toBe('2026-11-04T00:00:00Z');
    expect(nameDate('agents-to-dev-2026-10-20b')).toBe('2026-10-20T00:00:00Z');
    expect(nameDate('agents-to-dev-2026-02-30')).toBeNull();
    expect(nameDate('agents-to-dev-nightly')).toBeNull();
    expect(nameDate('feature/agents-to-dev-2026-11-04')).toBeNull();
    expect(hoursSince(null, 0)).toBe(Infinity);
    expect(hoursSince('not a date', 0)).toBe(Infinity);
  });

  it('orders rows by urgency as promotion-status prints them', () => {
    const rows = [...CAPTURES.values()].map(c => classify(c.repo, c.facts, c.nowMs));
    const ordered = byUrgency(rows).map(phaseOrReason);
    const rank = [...PHASES, 'no-agents-branch', 'unknown'];
    for (let i = 1; i < ordered.length; i++) {
      expect(rank.indexOf(ordered[i]!)).toBeGreaterThanOrEqual(rank.indexOf(ordered[i - 1]!));
    }
    expect(ordered[0]).toBe('anomaly-several-open');
    expect(ordered.at(-1)).toBe('unknown');
  });
});

// ---- the forge reader (forge.provider@1.1) -----------------------------------

/** The capture as the host's recorded `core:github` answers it. */
const CAPTURE = loadCapture(join(CAPTURED, 'index.json'));

/** A core service source answering `code` for `failRepo`'s calls, else `source`. */
function failingFor(source: CoreServiceSource, failRepo: string, code: string): CoreServiceSource {
  return async request => {
    const repo = (request.args as { repo?: { name?: string } } | undefined)?.repo;
    if (repo?.name === failRepo) {
      return { ok: false, code, error: `the provider answered ${code} for ${failRepo}` };
    }
    return source(request);
  };
}

describe('promotion-monitor forge reader (forge.provider@1.1)', () => {
  it('classifies the 99 captured repositories through the provider exactly as from the capture', async () => {
    const broker = brokeredForge(recordedCoreGithub(CAPTURE));
    const reader = createForgeReader(broker);
    const seen = new Set<string>();
    for (const b of INDEX.batches) {
      const nowMs = Date.parse(b.capturedAt);
      const out = await reader.fetchRepos(b.repos);
      expect([...out.keys()]).toEqual(b.repos);
      for (const repo of b.repos) {
        const viaProvider = classify(repo, out.get(repo)!.facts, nowMs);
        const direct = classify(repo, captured(repo).facts, nowMs);
        log(`${repo}: ${phaseOrReason(viaProvider)} (recorded ${captured(repo).expected.phase})`);
        // The same row, field for field, as the facts read straight from the capture give.
        expect(viaProvider, repo).toEqual(direct);
        expect(phaseOrReason(viaProvider), repo).toBe(captured(repo).expected.phase);
        expect(viaProvider.stabilisation ?? null, repo).toBe(captured(repo).expected.stabilisation);
        expect(viaProvider.pr?.number ?? null, repo).toBe(captured(repo).expected.pr);
        seen.add(phaseOrReason(viaProvider));
      }
    }
    // The two derived phases, through the provider too.
    for (const d of DERIVED) {
      const repos = new Map([
        [`metacraft-labs/${d.repo}`, { node: d.response.data.r0, errors: [] }],
      ]);
      const out = await createForgeReader(brokeredForge(recordedCoreGithub(repos))).fetchRepos([
        d.repo,
      ]);
      const row = classify(d.repo, out.get(d.repo)!.facts, Date.parse(d.capturedAt));
      expect(row).toEqual(classify(d.repo, d.response.data.r0, Date.parse(d.capturedAt)));
      expect(phaseOrReason(row), d.edit).toBe(d.expected.phase);
      seen.add(phaseOrReason(row));
    }
    // Anti-vacuity: every phase and both unclassified reasons went through it.
    for (const phase of PHASES) expect(seen, `no repository in ${phase}`).toContain(phase);
    expect(seen).toContain('unknown');
    expect(seen).toContain('no-agents-branch');
  });

  it('makes four calls per repository through the broker, with no token', async () => {
    const broker = brokeredForge(recordedCoreGithub(CAPTURE));
    const repos = INDEX.batches[2]!.repos;
    await createForgeReader(broker).fetchRepos(repos);
    log(JSON.stringify(broker.calls));
    expect(broker.calls[0]).toMatchObject({ provider: 'core:github', method: 'capabilities' });
    const perRepo = broker.calls.slice(1);
    expect(perRepo).toHaveLength(repos.length * 4);
    for (const repo of repos) {
      const mine = perRepo.filter(c => (c.args as any).repo.name === repo);
      expect(mine.map(c => c.method).sort(), repo).toEqual([
        'compareRefs',
        'getBranches',
        'listBranches',
        'listPullRequestHeads',
      ]);
      for (const c of mine) {
        expect((c.args as any).repo).toEqual({
          provider: 'github',
          owner: 'metacraft-labs',
          name: repo,
        });
      }
    }
    expect(perRepo.find(c => c.method === 'listBranches')!.args).toMatchObject({
      prefix: 'agents-to-dev-',
      first: 30,
      compareTo: 'dev',
    });
    expect(perRepo.find(c => c.method === 'listPullRequestHeads')!.args).toMatchObject({
      base: 'dev',
      last: 5,
    });
    expect(JSON.stringify(broker.calls)).not.toMatch(/token|secret|authorization/i);
  });

  it('a repository the provider does not know is unknown; one it could not read has no facts', async () => {
    const broker = brokeredForge(failingFor(recordedCoreGithub(CAPTURE), 'nim-pty', 'unavailable'));
    const repos = ['agent-harbor', 'codetracer-flame-server', 'nim-faststreams', 'nim-pty'];
    const rows = await collectRows(createForgeReader(broker), repos, 0);
    const byRepo = new Map(rows.map(r => [r.repo, r]));
    expect(byRepo.get('agent-harbor')).toMatchObject({ phase: null, unclassified: 'unknown' });
    expect(byRepo.get('agent-harbor')!.errors[0]).toMatch(
      /no repository metacraft-labs\/agent-harbor/,
    );
    // No agents branch: absent, not an error.
    expect(byRepo.get('codetracer-flame-server')).toMatchObject({
      unclassified: 'no-agents-branch',
      errors: [],
    });
    expect(byRepo.get('nim-faststreams')).toMatchObject({ phase: 'in-sync', errors: [] });
    expect(byRepo.get('nim-pty')).toMatchObject({ phase: null, unclassified: 'unknown' });
    expect(byRepo.get('nim-pty')!.errors).toEqual([
      'the provider answered unavailable for nim-pty',
    ]);
  });

  it('fails the whole read on any other provider failure, naming its code', async () => {
    for (const code of ['rate-limited', 'unauthorized', 'not-granted', 'failed']) {
      const broker = brokeredForge(failingFor(recordedCoreGithub(CAPTURE), 'nim-pty', code));
      const err = await createForgeReader(broker)
        .fetchRepos(['nim-faststreams', 'nim-pty'])
        .catch(e => e);
      expect(err, code).toBeInstanceOf(ForgeReadError);
      expect(err.code).toBe(code);
      expect(err.message).toContain('nim-pty');
    }
  });

  it('uses a provider with the 1.1 capabilities, and says when there is none', async () => {
    const core = brokeredForge(recordedCoreGithub(CAPTURE));
    // An X9c-style 1.0 provider listed first: no refs, compare or prChecks.
    const asked: string[] = [];
    const ctx = {
      listProviders: async () => [
        {
          plugin: 'github',
          interface: { name: 'forge.provider', version: { major: 1, minor: 0 } },
          implName: 'GithubForge',
        },
        ...(await core.listProviders('forge.provider')),
      ],
      invokeService: async (iface: string, provider: string, method: string, args: unknown) => {
        asked.push(`${provider}.${method}`);
        if (provider === 'github') {
          return {
            value: {
              reviews: true,
              reviewRequests: true,
              events: true,
              mergedBy: true,
              lineStats: false,
            },
          };
        }
        return core.invokeService(iface, provider, method, args);
      },
    };
    const out = await createForgeReader(ctx).fetchRepos(['nim-faststreams']);
    expect(out.get('nim-faststreams')!.facts.dev.compare).toEqual({ aheadBy: 0, behindBy: 0 });
    expect(asked.slice(0, 2)).toEqual(['github.capabilities', 'core:github.capabilities']);
    expect(asked.filter(a => a.startsWith('github.'))).toEqual(['github.capabilities']);

    const none = { listProviders: async () => [], invokeService: async () => undefined };
    const err = await createForgeReader(none)
      .fetchRepos(['nim-faststreams'])
      .catch(e => e);
    expect(err).toBeInstanceOf(ForgeReadError);
    expect(err.code).toBe('no-provider');
    expect(err.message).toMatch(/forge\.provider@1\.1/);
    expect(() => createForgeReader({} as never)).toThrow(/brokers no service calls/);
  });

  it('maps a pull request head the provider reports to the facts the phase model reads', () => {
    const facts = factsFrom(
      { items: [{ sha: 'a'.repeat(40) }] },
      { aheadBy: 3, behindBy: 1 },
      { items: [{ name: 'agents-to-dev-2026-11-04', sha: 'b'.repeat(40), aheadBy: 0 }] },
      {
        items: [
          {
            number: 7,
            url: 'https://github.com/o/r/pull/7',
            state: 'open',
            headRef: 'agents-to-dev-2026-11-04',
            head: { committedAt: '2026-11-04T10:00:00Z', checks: 'failure' },
          },
        ],
      },
    );
    expect(facts.dev).toEqual({ compare: { aheadBy: 3, behindBy: 1 } });
    expect(facts.a2d.nodes[0]!.toDev).toEqual({ behindBy: 0 });
    expect(facts.prs.nodes[0]).toMatchObject({
      state: 'OPEN',
      commits: {
        nodes: [
          {
            commit: {
              committedDate: '2026-11-04T10:00:00Z',
              statusCheckRollup: { state: 'FAILURE' },
            },
          },
        ],
      },
    });
    const row = classify('r', facts, Date.parse('2026-11-04T12:00:00Z'));
    expect(row.phase).toBe('pr-red');
    expect(row.pr.quietHours).toBeCloseTo(2, 6);
    // No comparison: dev or agents is missing.
    expect(
      classify('r', factsFrom({ items: [null] }, null, { items: [] }, { items: [] }), 0),
    ).toMatchObject({
      unclassified: 'no-agents-branch',
    });
  });

  it('declares forge.provider@1.1 in its manifest, and no egress or token', () => {
    const manifest = readJson(join(referencePluginsDir(), 'promotion-monitor', 'ah-plugin.json'));
    expect(manifest.experimental).toBe(true);
    // PMON-M3 (operator decision of 2026-11-22): owning sessions come from the
    // dedicated `sessions.read` capability, declared explicitly. PMON-M4 (the
    // same message's decision (2)): GitHub is read through forge.provider@1.1,
    // whose provider holds the credential, so no network or secret is declared.
    // PMON-M6 (the operator's decisions of 2026-11-26): the Git-visible facts
    // come from the repository state fetcher through its own explicit grant.
    expect(manifest.capabilities).toEqual({ sessions: ['read'], repositories: ['read'] });
    expect(manifest.consumes).toEqual([
      { interface: 'forge.provider', version: '1.1', cardinality: 'one' },
    ]);
  });
});

// ---- the repository state reader (repositories.read, PMON-M6) ----------------

const RECORDING_FILE = join(FIXTURES, 'repositories-read-2026-11-04.json');

/** Each captured repository's capture time, keyed as the capture is (`owner/name`). */
const CAPTURED_AT = new Map(
  INDEX.batches.flatMap(b =>
    b.repos.map(r => [r.includes('/') ? r : `metacraft-labs/${r}`, b.capturedAt] as const),
  ),
);

/** A row with its branches in name order. */
function byName<R extends { branches?: { name: string }[] }>(row: R): R {
  if (!row.branches) return row;
  const branches = [...row.branches].sort((a, b) =>
    a.name < b.name ? -1 : a.name > b.name ? 1 : 0,
  );
  return { ...row, branches };
}

/** The forge calls that read Git-visible facts, which the fetcher now answers. */
const GIT_METHODS = ['getBranches', 'compareRefs', 'listBranches'];

describe('promotion monitor phases from repository state', () => {
  it('the recorded repositories.read is the capture, field for field', () => {
    const derived = repositoriesReadFromCapture(CAPTURE, CAPTURED_AT);
    const recording: RepositoriesRecording = {
      about:
        "What repositories.read (protocol 1.8) answers for the promotion monitor's two calls on each repository of the 2026-11-04 capture (captured-2026-11-04/), derived from it by tests/helpers.ts repositoriesReadFromCapture. Written by tests/promotion-monitor-phases.test.ts with BLESS_GOLDENS=1.",
      capture: 'captured-2026-11-04/index.json',
      calls: RECORDED_REPOSITORY_CALLS,
      devTipPlaceholder: DEV_TIP_PLACEHOLDER,
      repos: derived,
    };
    if (process.env['BLESS_GOLDENS'] === '1') {
      writeFileSync(RECORDING_FILE, `${JSON.stringify(recording, null, 2)}\n`);
    }
    expect(readJson(RECORDING_FILE)).toEqual(recording);
    expect(Object.keys(derived)).toHaveLength(99);
  });

  it('gives every repository of the recorded campaign the phase PMON-M1 recorded, its Git facts from the fetcher', async () => {
    const recording: RepositoriesRecording = readJson(RECORDING_FILE);
    const repositories = recordedRepositories(recording.repos);
    const broker = brokeredForge(recordedCoreGithub(CAPTURE));
    const reader = createRepoStateReader({ ...broker, repositories });
    const seen = new Set<string>();
    for (const b of INDEX.batches) {
      const nowMs = Date.parse(b.capturedAt);
      const before = broker.calls.length;
      const out = await reader.fetchRepos(b.repos);
      expect([...out.keys()]).toEqual(b.repos);
      const forge = broker.calls.slice(before);
      for (const repo of b.repos) {
        const row = classify(repo, out.get(repo)!.facts, nowMs);
        const direct = classify(repo, captured(repo).facts, nowMs);
        log(`${repo}: ${phaseOrReason(row)} (recorded ${captured(repo).expected.phase})`);
        expect(phaseOrReason(row), repo).toBe(captured(repo).expected.phase);
        expect(row.stabilisation ?? null, repo).toBe(captured(repo).expected.stabilisation);
        expect(row.pr?.number ?? null, repo).toBe(captured(repo).expected.pr);
        // The same row, field for field, as the GraphQL capture gives (the
        // fetcher lists branches by name, GitHub in its own order).
        expect(byName(row), repo).toEqual(byName(direct));
        seen.add(phaseOrReason(row));

        // Where each half came from: the fetcher answered the Git half of every
        // repository it has fetched, and the forge only its pull requests.
        const mine = forge.filter(c => (c.args as any)?.repo?.name === repo).map(c => c.method);
        const inModel = recording.repos[canonicalOf(repo)]!.query.fetched;
        if (inModel) {
          expect(reader.lastRead.fromFetcher, repo).toContain(repo);
          expect(mine, repo).toEqual(['listPullRequestHeads']);
        } else {
          // Not in the tenant's model (not fetched yet): the forge's whole read.
          expect(reader.lastRead.fromForge, repo).toContain(repo);
          expect(mine.sort(), repo).toEqual([...GIT_METHODS, 'listPullRequestHeads'].sort());
        }
      }
    }
    // Anti-vacuity: every phase the capture holds and both unclassified
    // reasons went through the fetcher's facts, and the fetcher answered
    // almost all of the campaign.
    for (const phase of new Set(Object.values(INDEX.expected).map(e => e.phase))) {
      expect(seen, `no repository in ${phase}`).toContain(phase);
    }
    expect(seen).toContain('no-agents-branch');
    const queried = new Set(repositories.calls.filter(c => c.method === 'query').map(c => c.url));
    expect(queried.size).toBe(99);
    expect(repositories.calls.filter(c => c.method === 'compare')).toHaveLength(99);
    expect([...queried]).toContain(repoUrl('nim-pty'));
    const forgeGit = broker.calls.filter(c => GIT_METHODS.includes(c.method));
    expect(forgeGit.map(c => (c.args as any).repo.name).sort()).toEqual([
      'agent-harbor',
      'agent-harbor',
      'agent-harbor',
    ]);
  });

  it('falls back to the forge for every repository when repositories.read cannot answer', async () => {
    const repos = ['codetracer-flame-server', 'io-mon', 'nim-faststreams', 'nim-pty'];
    for (const code of ['unavailable', 'not-granted', 'shared-tier']) {
      const broker = brokeredForge(recordedCoreGithub(CAPTURE));
      let asked = 0;
      const refuse = async () => {
        asked++;
        throw Object.assign(new Error(`refused ${code}`), { code });
      };
      const reader = createRepoStateReader({
        ...broker,
        repositories: { query: refuse, compare: refuse },
      });
      const rows = await collectRows(reader, repos, CAPTURED_AT_MS);
      for (const r of rows)
        expect(phaseOrReason(r), `${code} ${r.repo}`).toBe(captured(r.repo).expected.phase);
      // The first repository told the capability cannot answer: asked once
      // (its query and comparison), not once per repository.
      expect(asked, code).toBe(2);
      expect(reader.lastRead.fallback, code).toMatch(new RegExp(`^${code}:`));
      expect(
        broker.calls.filter(c => c.method === 'getBranches'),
        code,
      ).toHaveLength(repos.length);
    }
    // A host with no ctx.repositories (before protocol 1.8): the forge, as before.
    const broker = brokeredForge(recordedCoreGithub(CAPTURE));
    const reader = createRepoStateReader(broker);
    const rows = await collectRows(reader, repos, CAPTURED_AT_MS);
    for (const r of rows) expect(phaseOrReason(r), r.repo).toBe(captured(r.repo).expected.phase);
    expect(broker.calls.filter(c => c.method === 'compareRefs')).toHaveLength(repos.length);
  });

  it('reads one repository from the forge when the fetcher has not fetched it, failed, or cannot compare agents', async () => {
    const recording: RepositoriesRecording = readJson(RECORDING_FILE);
    const repos = ['io-mon', 'nim-faststreams', 'nim-pty', 'nixos-modules'];
    const edited = structuredClone(recording.repos);
    // Not fetched yet: no round confirmed it.
    edited[canonicalOf('io-mon')]!.query.fetched = false;
    edited[canonicalOf('io-mon')]!.compare.fetched = false;
    // The mirror does not hold agents.
    edited[canonicalOf('nixos-modules')]!.compare.remotes[0]!.heads[0] = {
      head: 'agents',
      known: false,
    };
    const repositories = recordedRepositories(edited);
    const failing = {
      ...repositories,
      query: async (url: string, q: any) => {
        if (url === repoUrl('nim-pty'))
          throw Object.assign(new Error('mirror read failed'), { code: 'failed' });
        return repositories.query(url, q);
      },
    };
    const broker = brokeredForge(recordedCoreGithub(CAPTURE));
    const reader = createRepoStateReader({ ...broker, repositories: failing });
    const rows = await collectRows(reader, repos, CAPTURED_AT_MS);
    for (const r of rows) expect(phaseOrReason(r), r.repo).toBe(captured(r.repo).expected.phase);
    expect(reader.lastRead.fromFetcher).toEqual(['nim-faststreams']);
    expect(reader.lastRead.fromForge).toEqual(['io-mon', 'nim-pty', 'nixos-modules']);
    expect(
      broker.calls.filter(c => c.method === 'compareRefs').map(c => (c.args as any).repo.name),
    ).toEqual(['io-mon', 'nim-pty', 'nixos-modules']);
  });

  it('turns a query and a comparison into the facts the phase model reads', () => {
    const query = {
      canonical: 'github.com/o/r',
      fetched: true,
      remotes: [
        { state: 'ok', confirmedAt: '2026-11-01T00:00:00Z', branches: { agents: 'a'.repeat(40) } },
        {
          state: 'ok',
          confirmedAt: '2026-11-04T00:00:00Z',
          branches: { agents: 'b'.repeat(40), 'agents-to-dev-2026-11-04': 'c'.repeat(40) },
        },
      ],
    };
    const comparison = {
      canonical: 'github.com/o/r',
      fetched: true,
      remotes: [
        { baseTip: 'd'.repeat(40), heads: [{ head: 'agents', known: true, ahead: 9, behind: 9 }] },
        {
          baseTip: 'e'.repeat(40),
          heads: [
            { head: 'agents', known: true, ahead: 3, behind: 1 },
            { head: 'agents-foo', known: true, ahead: 1, behind: 0 },
            {
              head: 'agents-to-dev-2026-11-04',
              known: true,
              ahead: 2,
              behind: 0,
              committedAt: '2026-11-04T10:00:00Z',
            },
          ],
        },
      ],
    };
    // The remote confirmed last is read; a branch outside the promotion's is ignored.
    expect(gitFactsFrom(query, comparison)).toEqual({
      dev: { compare: { aheadBy: 3, behindBy: 1 } },
      agents: { target: { oid: 'b'.repeat(40) } },
      a2d: {
        nodes: [
          {
            name: 'agents-to-dev-2026-11-04',
            target: { oid: 'c'.repeat(40), committedDate: '2026-11-04T10:00:00Z' },
            toDev: { behindBy: 2 },
          },
        ],
      },
    });
    // No dev: no comparison; no agents: none either.
    const noDev = structuredClone(comparison);
    delete (noDev.remotes[1] as any).baseTip;
    expect(gitFactsFrom(query, noDev)!.dev).toBeNull();
    const noAgents = structuredClone(comparison);
    noAgents.remotes[1]!.heads = [];
    expect(gitFactsFrom(query, noAgents)).toMatchObject({ dev: { compare: null }, agents: null });
    expect(
      classify('r', { ...gitFactsFrom(query, noAgents), prs: { nodes: [] } }, 0),
    ).toMatchObject({
      unclassified: 'no-agents-branch',
    });
    // Not established: not fetched, no confirmed remote, a truncated
    // comparison, remotes that do not line up.
    expect(gitFactsFrom({ ...query, fetched: false }, comparison)).toBeNull();
    expect(
      gitFactsFrom(
        { ...query, remotes: query.remotes.map(r => ({ ...r, confirmedAt: undefined })) },
        comparison,
      ),
    ).toBeNull();
    const truncated = structuredClone(comparison);
    (truncated.remotes[1] as any).truncated = true;
    expect(gitFactsFrom(query, truncated)).toBeNull();
    expect(gitFactsFrom(query, { ...comparison, remotes: comparison.remotes.slice(1) })).toBeNull();
  });
});

/** The last batch's capture time (the live tests' clock), the clock of the reads above. */
const CAPTURED_AT_MS = Date.parse(INDEX.batches.at(-1)!.capturedAt);
