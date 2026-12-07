// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The promotion monitor's forge reader: the facts {@link classify} needs, read
 * through the host-brokered `forge.provider@1.1` (specs/Forge-CI-Provider-Contracts.md
 * § "Refs, comparisons and pull request checks (1.1)"; the operator's decision
 * (2) of 2026-11-22, milestones/2026-11-04-Promotion-Monitor.milestones.org
 * PMON-M4).
 *
 * Since PMON-M6 the Git-visible half of the facts comes from the Repository
 * State Fetcher through `repositories.read` (`repo-state-reader.mjs`), and the
 * forge is read only for what Git cannot see: {@link createForgeReader}'s
 * `fetchPullRequests` makes one call per repository,
 *
 *   listPullRequestHeads(into dev, last 5)        the newest pull requests with their
 *                                                 head's checks and commit date
 *
 * Its `fetchRepos` keeps the PMON-M4 read of the whole fact set, four calls per
 * repository at once, as the fallback for a repository the fetcher cannot
 * answer (no fetcher on this server, the capability not granted, or the
 * repository not fetched yet):
 *
 *   getBranches(agents)                           the `agents` tip (does it exist?)
 *   compareRefs(dev...agents)                     agents ahead / dev ahead
 *   listBranches(agents-to-dev-*, compareTo dev)  the stabilisation branches, their
 *                                                 tips and the commits dev lacks
 *   listPullRequestHeads(into dev, last 5)        as above
 *
 * The plugin holds no token and makes no network call: it consumes
 * `forge.provider` at minor 1.1 (its manifest's `consumes`), and on a server
 * whose GitHub token is configured the host offers it the server's own
 * provider, `core:github`, which reads GitHub with that token and batches the
 * calls of a refresh into one GraphQL query per 8 repositories, as dotfiles
 * `bin/promotion-status` does. The answers become the GitHub GraphQL
 * `repository` node the phase model reads (the shape of promotion-status's
 * `REPO_FIELDS`), so `phases.mjs` classifies exactly as before.
 *
 * A repository the provider does not know (`not-found`) or could not read
 * this time (`unavailable`, e.g. a 502 GitHub kept answering for it alone)
 * gets no facts and its errors, as a repository GitHub did not return did
 * before; any other failure (`rate-limited`, `unauthorized`, `not-granted`,
 * ...) fails the whole read, so the panel says why instead of showing every
 * repository as unknown.
 */

import { BRANCH_PREFIX } from './phases.mjs';

/** The owner a bare repository name belongs to, as promotion-status. */
export const DEFAULT_OWNER = 'metacraft-labs';

/** The interface the reader consumes. */
export const FORGE_INTERFACE = 'forge.provider';

/** The forge the repositories are on (`RepoRef.provider`). */
export const FORGE = 'github';

/** Stabilisation branches read per repository, as promotion-status (`first: 30`). */
export const BRANCHES_FIRST = 30;

/** Pull requests into `dev` read per repository, as promotion-status (`first: 5`). */
export const PULL_REQUESTS_LAST = 5;

/** The codes that leave one repository without facts instead of failing the read. */
export const PER_REPOSITORY_CODES = Object.freeze(['not-found', 'unavailable']);

/** A failed read: no provider, or a provider failure that is not per repository. */
export class ForgeReadError extends Error {
  /**
   * @param {string} message
   * @param {string} code the provider's or broker's code (`no-provider` when none was found)
   */
  constructor(message, code) {
    super(message);
    this.name = 'ForgeReadError';
    this.code = code;
  }
}

/**
 * A repository named by its GitHub URL (`https://github.com/<owner>/<name>`,
 * with an optional `.git` and trailing slash), the spelling an option field
 * marked `format: repository-url` takes (PMON-M6).
 */
const GITHUB_URL = /^https:\/\/github\.com\/([A-Za-z0-9._-]+)\/([A-Za-z0-9._-]+?)(?:\.git)?\/?$/;

/**
 * Whether a repository spec is a GitHub URL rather than `owner/name` or a
 * bare name.
 *
 * @param {string} spec
 */
export function isRepoUrl(spec) {
  return GITHUB_URL.test(spec);
}

/**
 * Split a repository spec: `name` (in {@link DEFAULT_OWNER}), `owner/name`,
 * or the repository's GitHub URL (`https://github.com/owner/name`).
 *
 * @param {string} spec
 * @param {string} [defaultOwner]
 * @returns {{ owner: string, name: string }}
 */
export function parseRepo(spec, defaultOwner = DEFAULT_OWNER) {
  const url = GITHUB_URL.exec(spec);
  if (url) return { owner: /** @type {string} */ (url[1]), name: /** @type {string} */ (url[2]) };
  const parts = spec.split('/');
  if (parts.length > 2 || parts.some(p => p.length === 0)) {
    throw new Error(
      `promotion-monitor: invalid repository "${spec}" (expected name, owner/name or https://github.com/owner/name)`,
    );
  }
  return parts.length === 2
    ? { owner: /** @type {string} */ (parts[0]), name: /** @type {string} */ (parts[1]) }
    : { owner: defaultOwner, name: /** @type {string} */ (parts[0]) };
}

/**
 * The GraphQL `repository` node {@link classify} reads, from the four answers.
 *
 * @param {{ items?: ({ sha: string } | null)[] } | null} tips `getBranches(["agents"])`
 * @param {{ aheadBy: number, behindBy: number } | null} comparison `compareRefs(dev, agents)`
 * @param {{ items?: { name: string, sha: string, committedAt?: string, aheadBy?: number }[] } | null} branches
 * @param {{ items?: any[] } | null} pulls `listPullRequestHeads`
 */
export function factsFrom(tips, comparison, branches, pulls) {
  const agents = tips?.items?.[0] ?? null;
  return {
    // dev...agents: aheadBy = agents commits dev lacks, behindBy = dev commits
    // agents lacks. Null when dev or agents does not exist.
    dev: comparison
      ? { compare: { aheadBy: comparison.aheadBy, behindBy: comparison.behindBy } }
      : null,
    agents: agents ? { target: { oid: agents.sha } } : null,
    a2d: {
      nodes: (branches?.items ?? []).map(b => ({
        name: b.name,
        target: { oid: b.sha, committedDate: b.committedAt ?? null },
        // GraphQL's `toDev: compare(headRef: "dev") { behindBy }` on the branch
        // counts the branch's commits dev lacks: the provider's `aheadBy`
        // against `compareTo: dev`. Unknown counts as not landed.
        toDev: { behindBy: typeof b.aheadBy === 'number' ? b.aheadBy : null },
      })),
    },
    prs: {
      nodes: (pulls?.items ?? []).map(pr => ({
        number: pr.number,
        headRefName: pr.headRef,
        state: String(pr.state).toUpperCase(),
        mergedAt: pr.mergedAt ?? null,
        url: pr.url,
        commits: {
          nodes: pr.head
            ? [
                {
                  commit: {
                    ...(typeof pr.head.committedAt === 'string'
                      ? { committedDate: pr.head.committedAt }
                      : {}),
                    statusCheckRollup:
                      typeof pr.head.checks === 'string'
                        ? { state: pr.head.checks.toUpperCase() }
                        : null,
                  },
                },
              ]
            : [],
        },
      })),
    },
  };
}

/**
 * @typedef {object} RepoFetch
 * @property {any} facts the `repository` node, or null when the provider had none
 * @property {string[]} errors why (may be empty)
 */

/**
 * @typedef {object} ForgeContext the part of the plugin context the reader uses
 * @property {(iface: string, repo?: any) => Promise<{ plugin: string }[]>} listProviders
 * @property {(iface: string, provider: string, method: string, args: unknown) => Promise<any>} invokeService
 */

/** The message of a failed call. */
function messageOf(/** @type {unknown} */ err) {
  return err instanceof Error ? err.message : String(err);
}

/** The code of a failed call (`failed` when it names none). */
function codeOf(/** @type {unknown} */ err) {
  const code = /** @type {{ code?: unknown }} */ (err ?? {}).code;
  return typeof code === 'string' && code.length > 0 ? code : 'failed';
}

/**
 * Create a reader over the plugin context's broker.
 *
 * @param {ForgeContext} ctx
 * @param {{ defaultOwner?: string }} [opts]
 */
export function createForgeReader(ctx, { defaultOwner = DEFAULT_OWNER } = {}) {
  if (typeof ctx?.listProviders !== 'function' || typeof ctx?.invokeService !== 'function') {
    throw new ForgeReadError('this plugin host brokers no service calls', 'no-provider');
  }

  /**
   * The first provider the broker lists for the repository's forge whose
   * capabilities have the 1.1 reads: all three for the whole fact set, the
   * pull request checks alone when only pull requests are read.
   *
   * @param {{ provider: string, owner: string, name: string }} repo
   * @param {boolean} [pullRequestsOnly]
   */
  async function chooseProvider(repo, pullRequestsOnly = false) {
    const providers = await ctx.listProviders(FORGE_INTERFACE, repo);
    for (const p of providers) {
      let caps;
      try {
        caps = (await ctx.invokeService(FORGE_INTERFACE, p.plugin, 'capabilities', {}))?.value;
      } catch {
        continue;
      }
      const refs = pullRequestsOnly || (caps?.refs === true && caps?.compare === true);
      if (refs && caps?.prChecks === true) return p.plugin;
    }
    throw new ForgeReadError(
      (pullRequestsOnly
        ? 'no GitHub forge provider with pull request checks '
        : 'no GitHub forge provider with branches, comparisons and pull request checks ') +
        '(forge.provider@1.1) is offered to this plugin; the server offers its own when its ' +
        'GitHub token is configured',
      'no-provider',
    );
  }

  /**
   * Run `calls` for every repository at once (the provider batches them) and
   * settle them: a failure that is not per repository fails the whole read.
   *
   * @template T
   * @param {string[]} repos
   * @param {boolean} pullRequestsOnly
   * @param {(call: (method: string, args: object) => Promise<any>, repo: { provider: string, owner: string, name: string }) => Promise<any>[]} calls
   * @param {(values: any[]) => T} build
   * @returns {Promise<Map<string, { value: T | null, errors: string[] }>>}
   */
  async function readAll(repos, pullRequestsOnly, calls, build) {
    /** @type {Map<string, { value: T | null, errors: string[] }>} */
    const out = new Map();
    if (repos.length === 0) return out;
    const refs = repos.map(spec => ({ spec, repo: { provider: FORGE, ...parseRepo(spec, defaultOwner) } }));
    const provider = await chooseProvider(/** @type {any} */ (refs[0]).repo, pullRequestsOnly);
    const call = (/** @type {string} */ method, /** @type {object} */ args) =>
      ctx.invokeService(FORGE_INTERFACE, provider, method, args);
    const read = await Promise.all(
      refs.map(async ({ spec, repo }) => {
        const settled = await Promise.allSettled(calls(call, repo));
        const failures = settled.flatMap(s => (s.status === 'rejected' ? [s.reason] : []));
        return { spec, settled, failures };
      }),
    );
    for (const { failures } of read) {
      const fatal = failures.find(err => !PER_REPOSITORY_CODES.includes(codeOf(err)));
      if (fatal) throw new ForgeReadError(messageOf(fatal), codeOf(fatal));
    }
    for (const { spec, settled, failures } of read) {
      if (failures.length > 0) {
        out.set(spec, { value: null, errors: [...new Set(failures.map(messageOf))] });
        continue;
      }
      out.set(spec, {
        value: build(settled.map(s => (s.status === 'fulfilled' ? s.value : null))),
        errors: [],
      });
    }
    return out;
  }

  /** The pull request read of one repository. */
  const pullRequestsCall = (
    /** @type {(method: string, args: object) => Promise<any>} */ call,
    /** @type {object} */ repo,
  ) => call('listPullRequestHeads', { repo, base: 'dev', last: PULL_REQUESTS_LAST });

  return {
    /**
     * Read every repository's whole fact set (the PMON-M4 read, four calls per
     * repository). Returns a Map in the order of `repos`.
     *
     * @param {string[]} repos repository specs
     * @returns {Promise<Map<string, RepoFetch>>}
     */
    async fetchRepos(repos) {
      const read = await readAll(
        repos,
        false,
        (call, repo) => [
          call('getBranches', { repo, names: ['agents'] }),
          call('compareRefs', { repo, base: 'dev', head: 'agents' }),
          call('listBranches', { repo, prefix: BRANCH_PREFIX, first: BRANCHES_FIRST, compareTo: 'dev' }),
          pullRequestsCall(call, repo),
        ],
        ([tips, comparison, branches, pulls]) => factsFrom(tips, comparison, branches, pulls),
      );
      return new Map([...read].map(([spec, { value, errors }]) => [spec, { facts: value, errors }]));
    },

    /**
     * Read only the pull requests into `dev` of every repository, with their
     * head's checks (PMON-M6: the Git-visible facts come from the repository
     * state fetcher). Returns a Map in the order of `repos`, each the `prs`
     * field of the GraphQL node (`{ nodes }`), or null with the errors when
     * the provider had none for it.
     *
     * @param {string[]} repos repository specs
     * @returns {Promise<Map<string, { prs: { nodes: any[] } | null, errors: string[] }>>}
     */
    async fetchPullRequests(repos) {
      const read = await readAll(
        repos,
        true,
        (call, repo) => [pullRequestsCall(call, repo)],
        ([pulls]) => factsFrom(null, null, null, pulls).prs,
      );
      return new Map([...read].map(([spec, { value, errors }]) => [spec, { prs: value, errors }]));
    },
  };
}
