// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { CORE_GITHUB_ID, type CoreServiceSource } from '../src/core-services.js';
import type {
  RepositoriesQuery,
  RepositoryChangeNotice,
  RepositoryCompareHead,
  RepositoryCompareHeads,
  RepositoryComparison,
  RepositoryState,
} from '../src/plugin-api.js';
import type { ProviderRef } from '../src/services.js';

/** Absolute path to the reference plugins directory (hello-panel, promotion-monitor). */
export function referencePluginsDir(): string {
  return fileURLToPath(new URL('../plugins', import.meta.url));
}

let helloPanelOnly: string | undefined;

/**
 * A plugins directory holding only the `hello-panel` reference plugin, for the
 * tests whose goldens describe a host that loads exactly that one plugin. The
 * reference directory also holds `promotion-monitor`, so it is linked into a
 * temporary directory (a junction on Windows, which needs no privilege).
 */
export function helloPanelPluginsDir(): string {
  if (!helloPanelOnly) {
    const dir = mkdtempSync(join(tmpdir(), 'ah-plugin-host-hello-only-'));
    symlinkSync(join(referencePluginsDir(), 'hello-panel'), join(dir, 'hello-panel'), 'junction');
    helloPanelOnly = dir;
    // Removes the link, not its target: rm does not follow symbolic links.
    process.once('exit', () => rmSync(dir, { recursive: true, force: true }));
  }
  return helloPanelOnly;
}

/** Absolute path to a test fixtures plugins directory. */
export function fixturePluginsDir(name: string): string {
  return fileURLToPath(new URL(`./fixtures/${name}`, import.meta.url));
}

/** Absolute path to the shared golden packets directory. */
export function goldensDir(): string {
  return fileURLToPath(
    new URL('../../../crates/ah-plugin-protocol/fixtures/goldens', import.meta.url),
  );
}

/** Load a shared golden packet by file stem. */
export function loadGolden(name: string): Record<string, unknown> {
  return JSON.parse(readFileSync(`${goldensDir()}/${name}.json`, 'utf8'));
}

/** Every shared golden packet file stem. */
export function allGoldenNames(): string[] {
  return readdirSync(goldensDir())
    .filter(f => f.endsWith('.json'))
    .map(f => f.replace(/\.json$/, ''))
    .sort();
}

/**
 * The broker half of a plugin context (`listProviders` / `invokeService`), as
 * the host offers it to a consumer of `forge.provider@1.1`, over a core
 * service source (e.g. the recorded `core:github`). A failed call rejects with
 * an `Error` carrying its `code`, as the worker API does. `calls` records each
 * call's method and arguments.
 */
export function brokeredForge(source: CoreServiceSource): {
  listProviders: (iface: string, repo?: unknown) => Promise<ProviderRef[]>;
  invokeService: (iface: string, provider: string, method: string, args: unknown) => Promise<any>;
  calls: { provider: string; method: string; args: unknown }[];
} {
  const calls: { provider: string; method: string; args: unknown }[] = [];
  return {
    calls,
    listProviders: async iface =>
      iface === 'forge.provider'
        ? [
            {
              plugin: CORE_GITHUB_ID,
              interface: { name: 'forge.provider', version: { major: 1, minor: 1 } },
              implName: CORE_GITHUB_ID,
            },
          ]
        : [],
    invokeService: async (iface, provider, method, args) => {
      calls.push({ provider, method, args });
      const answer = await source({
        pluginId: 'promotion-monitor',
        tenant: 't1',
        provider,
        interface: `${iface}@1.1`,
        method,
        args,
      });
      if (answer.ok) return answer.value;
      throw Object.assign(new Error(answer.error), { code: answer.code });
    },
  };
}

// ---- a recorded repositories.read (PMON-M6) ----------------------------------

/** What the recorded `repositories.read` answers for one repository. */
export interface RecordedRepository {
  query: RepositoryState;
  compare: RepositoryComparison;
}

/** The recording: what the monitor's two calls asked, and the answers by canonical form. */
export interface RepositoriesRecording {
  about?: string;
  capture?: string;
  calls: {
    query: { branchPrefix: string };
    compare: { base: string; branchPrefix: string };
  };
  /** The model's tip of `dev` is not in the capture: every existing `dev` resolves to this. */
  devTipPlaceholder: string;
  repos: Record<string, RecordedRepository>;
}

/** The calls the recording answers: the promotion monitor's (`repo-state-reader.mjs`). */
export const RECORDED_REPOSITORY_CALLS = Object.freeze({
  query: { branchPrefix: 'agents' },
  compare: { base: 'dev', branchPrefix: 'agents' },
});

/** The `dev` tip the recording names (the capture does not hold it). */
export const DEV_TIP_PLACEHOLDER = 'd'.repeat(40);

/**
 * The canonical form of a forge URL as `ah_git_remote_identity::canonicalize_remote`
 * writes it, for the `https://host/path` and `git@host:path` spellings the
 * tests use; `undefined` for anything else (as the core's "no canonical form").
 */
export function canonicalUrl(url: string): string | undefined {
  const m =
    /^https?:\/\/(?:[^@/]+@)?([^/:]+)(?::\d+)?\/(.+)$/.exec(url) ??
    /^(?:[^@/]+@)?([^/:]+):(.+)$/.exec(url);
  if (!m) return undefined;
  const path = m[2]!.replace(/\/+$/, '').replace(/\.git$/, '');
  return `${m[1]!.toLowerCase()}/${path.toLowerCase()}`;
}

/**
 * The `repositories.read` answers the Repository State Fetcher would give the
 * monitor's two calls for each captured repository (a GitHub GraphQL capture
 * as `loadCapture` returns it, with each repository's capture time), derived
 * field by field from the capture as `core:github`'s answers are:
 *
 * - `query(url, { branchPrefix: "agents" })`: `agents` and each
 *   `agents-to-dev-*` branch with its tip, confirmed at the capture time;
 * - `compare(url, "dev", { branchPrefix: "agents" })`: `baseTip` when the
 *   capture has `dev` (its tip is not captured: {@link DEV_TIP_PLACEHOLDER}),
 *   and per branch by name `ahead` (agents: `dev.compare.aheadBy`; a
 *   stabilisation branch: its `toDev.behindBy`, the commits dev lacks),
 *   `behind` where the capture has it (agents: `dev.compare.behindBy`) and
 *   `committedAt` where it has the tip's date;
 * - a repository GitHub did not return is not in the model: `fetched: false`.
 */
export function repositoriesReadFromCapture(
  capture: Map<string, { node: any; errors: any[] }>,
  capturedAt: Map<string, string>,
): Record<string, RecordedRepository> {
  const out: Record<string, RecordedRepository> = {};
  for (const [key, { node }] of capture) {
    const canonical = `github.com/${key}`.toLowerCase();
    if (!node) {
      out[canonical] = {
        query: { canonical, fetched: false, remotes: [] },
        compare: { canonical, fetched: false, remotes: [] },
      };
      continue;
    }
    const branches: Record<string, string> = {};
    const heads: RepositoryCompareHead[] = [];
    const agents = node.agents?.target;
    if (agents) {
      branches['agents'] = agents.oid;
      const cmp = node.dev?.compare;
      heads.push(
        cmp
          ? { head: 'agents', known: true, ahead: cmp.aheadBy, behind: cmp.behindBy }
          : { head: 'agents', known: false },
      );
    }
    const a2d = (node.a2d?.nodes ?? [])
      .filter((b: any) => typeof b?.name === 'string' && b.name.startsWith('agents-to-dev-'))
      .sort((a: any, b: any) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
    for (const b of a2d) {
      branches[b.name] = b.target.oid;
      const ahead = b.toDev?.behindBy;
      heads.push(
        node.dev && typeof ahead === 'number'
          ? {
              head: b.name,
              known: true,
              ahead,
              ...(typeof b.target.committedDate === 'string'
                ? { committedAt: b.target.committedDate }
                : {}),
            }
          : { head: b.name, known: false },
      );
    }
    const confirmedAt = capturedAt.get(key)!;
    out[canonical] = {
      query: {
        canonical,
        fetched: true,
        remotes: [{ state: 'ok', confirmedAt, branches }],
      },
      compare: {
        canonical,
        fetched: true,
        remotes: [{ ...(node.dev ? { baseTip: DEV_TIP_PLACEHOLDER } : {}), heads }],
      },
    };
  }
  return out;
}

/** A refused or unanswerable `repositories.read` call, as the worker API rejects it. */
function refused(code: string, message: string): Error {
  return Object.assign(new Error(message), { code });
}

/**
 * `ctx.repositories` answering from a recording (tests only): a query or
 * comparison the recording does not hold (another prefix or base) fails
 * `failed`, never invented; a URL with no canonical form is `invalid`.
 * `calls` records each call; `notify` hands a notice to the registered
 * handlers.
 */
export function recordedRepositories(
  repos: Record<string, RecordedRepository>,
  registerAnswer: (url: string) => { canonical: string } | { code: string } = url => {
    const canonical = canonicalUrl(url);
    return canonical ? { canonical } : { code: 'invalid' };
  },
) {
  const calls: { method: string; url: string; args: unknown[] }[] = [];
  const handlers: ((notice: RepositoryChangeNotice) => void | Promise<void>)[] = [];
  const lookup = (url: string): RecordedRepository | undefined => {
    const canonical = canonicalUrl(url);
    if (!canonical) throw refused('invalid', `${url} is not a forge URL`);
    return repos[canonical];
  };
  return {
    calls,
    async query(url: string, query: RepositoriesQuery = {}): Promise<RepositoryState> {
      calls.push({ method: 'query', url, args: [query] });
      const hit = lookup(url);
      if (query.branchPrefix !== RECORDED_REPOSITORY_CALLS.query.branchPrefix || query.relations) {
        throw refused('failed', `the recording holds no query ${JSON.stringify(query)}`);
      }
      return structuredClone(
        hit?.query ?? { canonical: canonicalUrl(url)!, fetched: false, remotes: [] },
      );
    },
    async compare(
      url: string,
      base: string,
      heads: RepositoryCompareHeads,
    ): Promise<RepositoryComparison> {
      calls.push({ method: 'compare', url, args: [base, heads] });
      const hit = lookup(url);
      const want = RECORDED_REPOSITORY_CALLS.compare;
      if (
        base !== want.base ||
        !('branchPrefix' in heads) ||
        heads.branchPrefix !== want.branchPrefix
      ) {
        throw refused(
          'failed',
          `the recording holds no comparison of ${base} with ${JSON.stringify(heads)}`,
        );
      }
      return structuredClone(
        hit?.compare ?? { canonical: canonicalUrl(url)!, fetched: false, remotes: [] },
      );
    },
    async registerInterest(url: string): Promise<{ canonical: string }> {
      calls.push({ method: 'registerInterest', url, args: [] });
      const answer = registerAnswer(url);
      if ('code' in answer) throw refused(answer.code, `interest in ${url} refused`);
      return answer;
    },
    onChanged(handler: (notice: RepositoryChangeNotice) => void | Promise<void>): void {
      handlers.push(handler);
    },
    async notify(notice: RepositoryChangeNotice): Promise<void> {
      for (const h of handlers) await h(notice);
    },
  };
}
