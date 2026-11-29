// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Core providers (protocol 1.4, specs/Plugin-Framework.md § Services and
 * Composition, "Core providers"; the operator's decision (2) of 2026-11-22,
 * milestones/2026-11-04-Promotion-Monitor.milestones.org PMON-M4).
 *
 * A core provider is a service the **server** implements for consumer
 * plugins: today `core:github`, the server's own `forge.provider@1.1` for
 * GitHub, which reads GitHub with the server's own token so a plugin never
 * holds one. The supervisor names the core providers in the host's
 * environment ({@link CORE_PROVIDERS_ENV}: ids and interfaces, never a
 * credential); the broker lists them to a consumer beside its plugin
 * providers and sends a call to one of them to the core (`service/invoke` on
 * stdout, answered by one `service/result`; see `serve.ts`).
 *
 * **Recorded provider (tests only).** When the host's environment sets
 * `AH_PLUGIN_HTTP_FIXTURES` to a directory holding {@link RECORDED_CORE_GITHUB_FILE}
 * (`{ "index": "<capture index.json, relative to the file>" }`), the host
 * offers `core:github` itself and answers it from that recorded GitHub capture
 * (the layout of `tests/fixtures/promotion-monitor/captured-2026-11-04/`)
 * instead of asking the core: {@link recordedCoreGithub}. The variable belongs
 * to whoever starts the host (a test), never to a tenant. Its normalization is
 * the one the server's provider applies to the same GraphQL fields
 * (`crates/ah-rest-server/src/plugin_forge_github.rs`); both are pinned by one
 * golden (`tests/fixtures/promotion-monitor/core-github-2026-11-04.json`).
 */

import { existsSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';

/** The host environment variable naming the core providers (JSON list). */
export const CORE_PROVIDERS_ENV = 'AH_PLUGIN_HOST_CORE_PROVIDERS';
/** The prefix every core provider id carries (no plugin id contains `:`). */
export const CORE_PROVIDER_PREFIX = 'core:';
/** The server's GitHub forge provider. */
export const CORE_GITHUB_ID = 'core:github';
/** The test recordings variable (shared with the X9c providers' transport seam). */
export const FIXTURES_ENV = 'AH_PLUGIN_HTTP_FIXTURES';
/** The file in that directory that makes the host offer a recorded `core:github`. */
export const RECORDED_CORE_GITHUB_FILE = 'core-github.json';

/** A core provider as the supervisor announces it. */
export interface CoreProviderDecl {
  /** `core:<name>`. */
  id: string;
  /** The interface and minor it implements, `forge.provider@1.1`. */
  interface: string;
  /** The forge it serves (`RepoRef.provider`), for a forge provider. */
  forge?: string;
}

/** One brokered call to a core provider (the broker has checked the consumer). */
export interface CoreServiceRequest {
  pluginId: string;
  tenant: string;
  provider: string;
  /** The negotiated interface, `forge.provider@1.1`. */
  interface: string;
  method: string;
  args: unknown;
}

/** A core provider's answer, or why it failed (`code`: not-found, rate-limited, …). */
export type CoreServiceAnswer =
  | { ok: true; value: unknown }
  | { ok: false; code: string; error: string };

/** Where a broker sends calls to core providers. */
export type CoreServiceSource = (request: CoreServiceRequest) => Promise<CoreServiceAnswer>;

/** The core providers `env` names (malformed entries are dropped). */
export function coreProvidersFromEnv(
  env: Record<string, string | undefined> = process.env,
): CoreProviderDecl[] {
  const raw = env[CORE_PROVIDERS_ENV];
  if (!raw) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return [];
  }
  if (!Array.isArray(parsed)) return [];
  const out: CoreProviderDecl[] = [];
  for (const entry of parsed) {
    const e = entry as Record<string, unknown> | null;
    if (!e || typeof e['id'] !== 'string' || typeof e['interface'] !== 'string') continue;
    if (!e['id'].startsWith(CORE_PROVIDER_PREFIX)) continue;
    out.push({
      id: e['id'],
      interface: e['interface'],
      ...(typeof e['forge'] === 'string' ? { forge: e['forge'] } : {}),
    });
  }
  return out;
}

// ---------------------------------------------------------------------------
// The recorded `core:github` (tests only).
// ---------------------------------------------------------------------------

/** The owner a bare repository name in a capture index belongs to. */
const CAPTURE_DEFAULT_OWNER = 'metacraft-labs';

/** One captured repository: its GraphQL `repository` node and its errors. */
export interface CapturedRepo {
  node: any;
  errors: any[];
}

/**
 * Load a capture (`index.json` with `batches: [{ file, repos }]`, each batch a
 * GraphQL response whose aliases `r<j>` follow `repos`). Keyed by
 * `owner/name`; a bare name is in metacraft-labs.
 */
export function loadCapture(indexFile: string): Map<string, CapturedRepo> {
  const index = JSON.parse(readFileSync(indexFile, 'utf8')) as {
    batches?: { file: string; repos: string[] }[];
  };
  const repos = new Map<string, CapturedRepo>();
  for (const batch of index.batches ?? []) {
    const body = JSON.parse(readFileSync(join(dirname(indexFile), batch.file), 'utf8'));
    batch.repos.forEach((spec, j) => {
      const alias = `r${j}`;
      const key = spec.includes('/') ? spec : `${CAPTURE_DEFAULT_OWNER}/${spec}`;
      const errors = Array.isArray(body.errors)
        ? body.errors.filter((e: any) => Array.isArray(e?.path) && e.path[0] === alias)
        : [];
      repos.set(key, { node: body.data?.[alias] ?? null, errors });
    });
  }
  return repos;
}

/** What the capture's query read: what a recorded call may ask for. */
const RECORDED = Object.freeze({
  compare: { base: 'dev', head: 'agents' },
  tips: ['agents'],
  prefix: 'agents-to-dev-',
  compareTo: 'dev',
  prBase: 'dev',
  prLast: 5,
});

/** The capabilities the server's `core:github` reports (`plugin_forge_github::capabilities`). */
export const CORE_GITHUB_CAPABILITIES = Object.freeze({
  reviews: false,
  reviewRequests: false,
  events: false,
  mergedBy: false,
  lineStats: false,
  history: false,
  refs: true,
  compare: true,
  prChecks: true,
});

class CallError extends Error {
  constructor(
    readonly code: string,
    message: string,
  ) {
    super(message);
  }
}

const notRecorded = (what: string): CallError =>
  new CallError('failed', `the recording holds no ${what}`);

/** The forge's rollup state, lower-cased, or null (no checks). */
function checksOf(state: unknown): string | null {
  return typeof state === 'string' ? state.toLowerCase() : null;
}

/** The GitHub `repository` node of a call's repo, or a `not-found` error. */
function nodeOf(repos: Map<string, CapturedRepo>, args: any): CapturedRepo & { node: any } {
  const repo = args?.repo;
  if (!repo || typeof repo.owner !== 'string' || typeof repo.name !== 'string') {
    throw new CallError('invalid', 'the call needs `repo` ({ provider, owner, name })');
  }
  if (repo.provider !== 'github') {
    throw new CallError(
      'invalid',
      `core:github reads GitHub repositories, not a ${repo.provider} one`,
    );
  }
  const hit = repos.get(`${repo.owner}/${repo.name}`);
  if (!hit || !hit.node) {
    const why = hit?.errors.map(e => e.message).join('; ');
    throw new CallError(
      'not-found',
      `GitHub has no repository ${repo.owner}/${repo.name} the server's token can see${why ? ` (${why})` : ''}`,
    );
  }
  return hit;
}

/** Answer one call from the capture, as the server's provider would. */
function answerRecorded(repos: Map<string, CapturedRepo>, method: string, args: any): unknown {
  switch (method) {
    case 'id':
      return { value: 'github' };
    case 'capabilities':
      return { value: { ...CORE_GITHUB_CAPABILITIES } };
    case 'compareRefs': {
      const { node } = nodeOf(repos, args);
      if (args.base !== RECORDED.compare.base || args.head !== RECORDED.compare.head) {
        throw notRecorded(`comparison ${String(args.base)}...${String(args.head)}`);
      }
      const cmp = node.dev?.compare;
      return cmp ? { aheadBy: cmp.aheadBy, behindBy: cmp.behindBy } : null;
    }
    case 'getBranches': {
      const { node } = nodeOf(repos, args);
      const names: unknown[] = Array.isArray(args.names) ? args.names : [];
      return {
        items: names.map(name => {
          if (!RECORDED.tips.includes(String(name))) throw notRecorded(`tip of ${String(name)}`);
          const target = node[String(name)]?.target;
          if (!target) return null;
          return {
            name,
            sha: target.oid,
            ...(typeof target.committedDate === 'string'
              ? { committedAt: target.committedDate }
              : {}),
          };
        }),
      };
    }
    case 'listBranches': {
      const { node } = nodeOf(repos, args);
      const prefix = String(args.prefix ?? '');
      const compareTo = args.compareTo;
      if (
        prefix !== RECORDED.prefix ||
        (compareTo !== undefined && compareTo !== RECORDED.compareTo)
      ) {
        throw notRecorded(`branch listing for ${prefix} against ${String(compareTo)}`);
      }
      const first = typeof args.first === 'number' ? args.first : 30;
      const found = (node.a2d?.nodes ?? [])
        // GitHub's `query` matches anywhere in a name: only a real prefix counts.
        .filter((b: any) => typeof b?.name === 'string' && b.name.startsWith(prefix))
        .map((b: any) => ({
          name: b.name,
          sha: b.target.oid,
          ...(typeof b.target.committedDate === 'string'
            ? { committedAt: b.target.committedDate }
            : {}),
          ...(compareTo !== undefined && typeof b.toDev?.behindBy === 'number'
            ? { aheadBy: b.toDev.behindBy }
            : {}),
        }));
      return found.length > first
        ? { items: found.slice(0, first), truncated: true }
        : { items: found };
    }
    case 'listPullRequestHeads': {
      const { node } = nodeOf(repos, args);
      const last = typeof args.last === 'number' ? args.last : 5;
      if (args.base !== RECORDED.prBase || last > RECORDED.prLast) {
        throw notRecorded(`last ${last} pull requests into ${String(args.base)}`);
      }
      return {
        items: (node.prs?.nodes ?? []).slice(0, last).map((pr: any) => {
          const commit = pr.commits?.nodes?.[0]?.commit;
          return {
            number: pr.number,
            url: pr.url,
            state: String(pr.state).toLowerCase(),
            headRef: pr.headRefName,
            ...(typeof pr.mergedAt === 'string' ? { mergedAt: pr.mergedAt } : {}),
            ...(commit
              ? {
                  head: {
                    ...(typeof commit.committedDate === 'string'
                      ? { committedAt: commit.committedDate }
                      : {}),
                    checks: checksOf(commit.statusCheckRollup?.state),
                  },
                }
              : {}),
          };
        }),
      };
    }
    default:
      throw new CallError(
        'unsupported',
        `core:github serves only the forge.provider@1.1 refs, compare and prChecks methods, not ${method}`,
      );
  }
}

/**
 * A `core:github` answering from a recorded capture (`repos`, as
 * {@link loadCapture} returns it; a test may edit nodes first).
 */
export function recordedCoreGithub(repos: Map<string, CapturedRepo>): CoreServiceSource {
  return async request => {
    if (request.provider !== CORE_GITHUB_ID) {
      return { ok: false, code: 'no-provider', error: `no core provider ${request.provider}` };
    }
    try {
      return { ok: true, value: answerRecorded(repos, request.method, request.args) };
    } catch (err) {
      return err instanceof CallError
        ? { ok: false, code: err.code, error: err.message }
        : { ok: false, code: 'failed', error: String(err) };
    }
  };
}

/** The declaration of `core:github`. */
export const CORE_GITHUB_DECL: CoreProviderDecl = Object.freeze({
  id: CORE_GITHUB_ID,
  interface: 'forge.provider@1.1',
  forge: 'github',
});

/**
 * The recorded `core:github` the host's environment selects (tests only), or
 * `undefined` when it selects none.
 */
export function recordedCoreServicesFromEnv(
  env: Record<string, string | undefined> = process.env,
): { providers: CoreProviderDecl[]; source: CoreServiceSource } | undefined {
  const dir = env[FIXTURES_ENV];
  if (!dir) return undefined;
  const file = join(dir, RECORDED_CORE_GITHUB_FILE);
  if (!existsSync(file)) return undefined;
  const spec = JSON.parse(readFileSync(file, 'utf8')) as { index?: unknown };
  if (typeof spec.index !== 'string') throw new Error(`${file} names no "index"`);
  const repos = loadCapture(resolve(dirname(file), spec.index));
  return { providers: [CORE_GITHUB_DECL], source: recordedCoreGithub(repos) };
}
