// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The promotion monitor's repository state reader (PMON-M6,
 * milestones/2026-11-04-Promotion-Monitor.milestones.org; the operator's
 * decision (1) of 2026-11-26): the Git-visible half of the facts
 * {@link classify} needs comes from Agent Harbor's Repository State Fetcher
 * through the `repositories.read` capability (protocol 1.7 and 1.8,
 * specs/Plugin-Framework.md § "Repositories read",
 * specs/Repository-State-Fetcher.md § "Promotion monitor"), and only pull
 * requests and their checks from the forge (`forge-reader.mjs`,
 * `listPullRequestHeads`). Per repository it asks, at once:
 *
 *   ctx.repositories.query(url, { branchPrefix: "agents" })
 *       the model's `agents` and `agents-to-dev-*` branches and tips, and when
 *       a round last confirmed them
 *   ctx.repositories.compare(url, "dev", { branchPrefix: "agents" })
 *       whether `dev` exists (its resolved tip), and per branch the commits it
 *       has that `dev` lacks, the reverse, and its tip's committer date
 *
 * (the prefix `agents` lists `agents` itself and every `agents-to-dev-*`
 * branch; other names it matches are ignored) and turns the answers into the
 * same GraphQL `repository` node the forge reader builds, so the phase model
 * classifies exactly as before.
 *
 * The specs do not say what a plugin does when the fetcher cannot answer, so
 * the monitor keeps working on the forge (PMON-M4's reads) where it cannot:
 *
 *   - the capability refused or unavailable for the whole read (`not-granted`,
 *     `shared-tier`, `unavailable`: no fetcher on this server, or a core of
 *     protocol 1.7 or older that drops `repositories/compare`; or a host with
 *     no `ctx.repositories`): every repository is read from the forge, as
 *     before PMON-M6;
 *   - one repository not fetched yet (`fetched: false`: not in the tenant's
 *     model, or no round confirmed it), compared past the 1000-branch limit,
 *     with its `agents` branch unknown to the mirror, or whose read failed
 *     (`failed`, `invalid`): that repository alone is read from the forge.
 *
 * Interest (`ctx.repositories.registerInterest`) is registered for the
 * repositories the options name by URL (`format: repository-url`); the core
 * accepts no other (`owner/name` has no canonical form). A repository named
 * `owner/name` is still queried by its GitHub URL: the fetcher answers it when
 * its model already holds the remote (an enrolled workspace or a checkout on
 * that server), else it is read from the forge.
 */

import { BRANCH_PREFIX } from './phases.mjs';
import { DEFAULT_OWNER, createForgeReader, isRepoUrl, parseRepo } from './forge-reader.mjs';

/** The base the promotion compares with. */
export const BASE_BRANCH = 'dev';

/** The branch promoted into the base. */
export const AGENTS_BRANCH = 'agents';

/** The prefix whose branches the reader asks for: `agents` and `agents-to-dev-*`. */
export const GIT_PREFIX = AGENTS_BRANCH;

/**
 * The refusals that say the capability cannot answer at all, so the whole read
 * goes to the forge.
 */
export const CAPABILITY_CODES = Object.freeze(['not-granted', 'shared-tier', 'unavailable']);

/**
 * The GitHub URL a repository spec names (`name`, `owner/name` or the URL).
 *
 * @param {string} spec
 * @param {string} [defaultOwner]
 */
export function repoUrl(spec, defaultOwner = DEFAULT_OWNER) {
  const { owner, name } = parseRepo(spec, defaultOwner);
  return `https://github.com/${owner}/${name}`;
}

/**
 * The canonical form the fetcher keys a repository by (`host/path`, lower
 * case, as `ah_git_remote_identity::canonicalize_remote` writes it), and that
 * a `repositories/changed` notice names.
 *
 * @param {string} spec
 * @param {string} [defaultOwner]
 */
export function canonicalOf(spec, defaultOwner = DEFAULT_OWNER) {
  const { owner, name } = parseRepo(spec, defaultOwner);
  return `github.com/${owner}/${name}`.toLowerCase();
}

/**
 * Whether a branch is one the phase model reads: `dev`, `agents` or an
 * `agents-to-dev-*` branch.
 *
 * @param {string} name
 */
export function isPromotionBranch(name) {
  return name === BASE_BRANCH || name === AGENTS_BRANCH || name.startsWith(BRANCH_PREFIX);
}

/**
 * Whether a `repositories/changed` notice moves a branch the phase model
 * reads. A notice of a state change alone, or of other branches, does not.
 *
 * @param {{ branches?: { name: string }[] } | null | undefined} notice
 */
export function noticeTouchesPromotion(notice) {
  return (notice?.branches ?? []).some(b => typeof b?.name === 'string' && isPromotionBranch(b.name));
}

/**
 * The Git half of the GraphQL `repository` node {@link classify} reads (`dev`,
 * `agents`, `a2d`), from a query and a comparison of one repository, or
 * `null` when they do not establish it (not fetched yet, no confirmed remote,
 * a comparison past its branch limit, or `agents` unknown to the mirror), in
 * which case the forge is asked instead.
 *
 * Of several remotes of the canonical form, the one a round confirmed last is
 * read; the query and the comparison list the remotes in the same order.
 *
 * @param {any} state what `ctx.repositories.query` answered
 * @param {any} comparison what `ctx.repositories.compare` answered
 */
export function gitFactsFrom(state, comparison) {
  if (!state?.fetched || !comparison?.fetched) return null;
  const remotes = state.remotes ?? [];
  if (remotes.length !== (comparison.remotes ?? []).length) return null;
  let best = -1;
  for (let i = 0; i < remotes.length; i++) {
    const at = Date.parse(remotes[i]?.confirmedAt ?? '');
    if (Number.isNaN(at)) continue;
    if (best < 0 || at > Date.parse(/** @type {string} */ (remotes[best]?.confirmedAt))) best = i;
  }
  if (best < 0) return null;
  const remote = remotes[best];
  const compared = comparison.remotes[best];
  if (compared.truncated) return null;
  const tips = remote.branches ?? {};
  /** @type {{ head: string, known: boolean, ahead?: number, behind?: number, committedAt?: string }[]} */
  const heads = Array.isArray(compared.heads) ? compared.heads : [];
  const agents = heads.find(h => h.head === AGENTS_BRANCH) ?? null;
  const devExists = typeof compared.baseTip === 'string';
  // Both branches are in the model but the mirror cannot compare them.
  if (devExists && agents && (!agents.known || typeof agents.ahead !== 'number')) return null;
  return {
    // dev...agents: aheadBy = agents commits dev lacks, behindBy = dev commits
    // agents lacks. Null when dev does not exist; no comparison when agents
    // does not.
    dev: devExists
      ? {
          compare: agents
            ? { aheadBy: /** @type {number} */ (agents.ahead), behindBy: agents.behind ?? 0 }
            : null,
        }
      : null,
    agents: agents ? { target: { oid: tips[AGENTS_BRANCH] ?? null } } : null,
    a2d: {
      nodes: heads
        .filter(h => h.head.startsWith(BRANCH_PREFIX))
        .map(h => ({
          name: h.head,
          target: {
            oid: tips[h.head] ?? null,
            committedDate: h.known && typeof h.committedAt === 'string' ? h.committedAt : null,
          },
          // The branch's commits dev lacks (GraphQL's `toDev.behindBy`):
          // the comparison's `ahead` with dev as the base. Unknown counts as
          // not landed.
          toDev: { behindBy: h.known && typeof h.ahead === 'number' ? h.ahead : null },
        })),
    },
  };
}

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
 * The `repositories.read` API a context offers (`ctx.repositories`, protocol
 * 1.8: `query` and `compare`), or `null` on a host that predates it.
 *
 * @param {any} ctx
 */
export function repositoriesApi(ctx) {
  const api = ctx?.repositories;
  return api && typeof api.query === 'function' && typeof api.compare === 'function' ? api : null;
}

/**
 * @typedef {object} RepoStateRead what the last `fetchRepos` read where
 * @property {string[]} fromFetcher the repositories whose Git facts came from the fetcher
 * @property {string[]} fromForge the repositories read wholly from the forge
 * @property {string | null} fallback why every repository went to the forge, or null
 */

/**
 * Create a reader over the plugin context: Git facts from `ctx.repositories`,
 * pull requests from the forge reader.
 *
 * @param {any} ctx the plugin context
 * @param {{ defaultOwner?: string, forge?: ReturnType<typeof createForgeReader> }} [opts]
 */
export function createRepoStateReader(ctx, { defaultOwner = DEFAULT_OWNER, forge } = {}) {
  const forgeReader = forge ?? createForgeReader(ctx, { defaultOwner });
  const repositories = repositoriesApi(ctx);
  /** Canonical forms whose interest the core accepted. */
  const registered = new Set();
  /** @type {RepoStateRead} */
  let last = { fromFetcher: [], fromForge: [], fallback: null };

  /**
   * One repository's Git facts from the fetcher, or `null` when it cannot
   * establish them. Rejects when the capability cannot answer at all.
   *
   * @param {string} spec
   */
  async function readGit(spec) {
    const url = repoUrl(spec, defaultOwner);
    try {
      const [state, comparison] = await Promise.all([
        repositories.query(url, { branchPrefix: GIT_PREFIX }),
        repositories.compare(url, BASE_BRANCH, { branchPrefix: GIT_PREFIX }),
      ]);
      return gitFactsFrom(state, comparison);
    } catch (err) {
      if (CAPABILITY_CODES.includes(codeOf(err))) throw err;
      return null;
    }
  }

  return {
    /**
     * Read every repository: Git facts from the fetcher, pull requests from
     * the forge; a repository the fetcher cannot answer is read wholly from
     * the forge. Returns a Map in the order of `repos`.
     *
     * @param {string[]} repos repository specs
     * @returns {Promise<Map<string, { facts: any, errors: string[] }>>}
     */
    async fetchRepos(repos) {
      if (!repositories || repos.length === 0) {
        last = {
          fromFetcher: [],
          fromForge: [...repos],
          fallback: repositories ? null : 'this host offers no repositories.read',
        };
        return forgeReader.fetchRepos(repos);
      }
      /** @type {Map<string, any>} */
      const git = new Map();
      try {
        // The first answer tells whether the capability answers at all, so a
        // server without a fetcher is asked once, not once per repository.
        git.set(repos[0], await readGit(/** @type {string} */ (repos[0])));
        const rest = await Promise.all(repos.slice(1).map(async spec => [spec, await readGit(spec)]));
        for (const [spec, facts] of rest) git.set(spec, facts);
      } catch (err) {
        last = { fromFetcher: [], fromForge: [...repos], fallback: `${codeOf(err)}: ${messageOf(err)}` };
        return forgeReader.fetchRepos(repos);
      }
      const fromFetcher = repos.filter(spec => git.get(spec) !== null);
      const fromForge = repos.filter(spec => git.get(spec) === null);
      last = { fromFetcher, fromForge, fallback: null };
      const [pulls, whole] = await Promise.all([
        forgeReader.fetchPullRequests(fromFetcher),
        forgeReader.fetchRepos(fromForge),
      ]);
      /** @type {Map<string, { facts: any, errors: string[] }>} */
      const out = new Map();
      for (const spec of repos) {
        const facts = git.get(spec);
        if (facts === null) {
          out.set(spec, /** @type {{ facts: any, errors: string[] }} */ (whole.get(spec)));
          continue;
        }
        const read = /** @type {{ prs: any, errors: string[] }} */ (pulls.get(spec));
        // A repository the forge does not know, or could not read this time,
        // has no facts, as in the forge's own read.
        out.set(spec, read.prs ? { facts: { ...facts, prs: read.prs }, errors: [] } : { facts: null, errors: read.errors });
      }
      return out;
    },

    /**
     * Register interest in each repository the options name by URL, so the
     * fetcher fetches it and notices its changes; one the core accepted is not
     * asked again. A refusal is not an error: the repository is still read,
     * from the model when it holds it, else from the forge.
     *
     * @param {string[]} urls the URLs as the options write them
     * @returns {Promise<{ url: string, canonical?: string, code?: string }[]>}
     */
    async registerInterest(urls) {
      if (!repositories || typeof repositories.registerInterest !== 'function') return [];
      const asked = urls.filter(url => isRepoUrl(url) && !registered.has(canonicalOf(url, defaultOwner)));
      return Promise.all(
        asked.map(async url => {
          try {
            const { canonical } = await repositories.registerInterest(url);
            registered.add(canonicalOf(url, defaultOwner));
            return { url, canonical };
          } catch (err) {
            return { url, code: codeOf(err) };
          }
        }),
      );
    },

    /** Where the last `fetchRepos` read each repository (for tests and logs). */
    get lastRead() {
      return last;
    },
  };
}
