// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The promotion monitor's forge reader: the facts {@link classify} needs, read
 * from the GitHub GraphQL API in batches, as dotfiles `bin/promotion-status`
 * reads them.
 *
 * One query asks for up to {@link DEFAULT_BATCH} repositories, each under an
 * alias `r<j>` with the fields of {@link REPO_FIELDS}. GitHub answers HTTP 502
 * when a query is too expensive to complete in time; the reader then halves its
 * batch and asks again, and keeps the smaller batch for the rest of the run.
 * https://docs.github.com/en/graphql/overview/rate-limits-and-query-limits-for-the-graphql-api
 *
 * The HTTP call goes through an injected `fetch` (the WHATWG signature), so the
 * tests replay recorded responses with no network. The plugin declares the
 * egress (`network: ["api.github.com"]`) and the token (`secrets:
 * ["github_token"]`) in its manifest; the token is sent only in the
 * `Authorization` header and never appears in a result.
 */

/** The GitHub GraphQL endpoint. https://docs.github.com/en/graphql/guides/forming-calls-with-graphql */
export const GRAPHQL_ENDPOINT = 'https://api.github.com/graphql';

/** Repositories per query, as promotion-status. */
export const DEFAULT_BATCH = 8;

/** The owner a bare repository name belongs to, as promotion-status. */
export const DEFAULT_OWNER = 'metacraft-labs';

/**
 * The fields read per repository: promotion-status's `REPO_FIELDS` (the
 * `dev...agents` comparison, the `agents` tip, up to 30 `agents-to-dev-*`
 * branches with their tip, tip date and containment in `dev`, and the last 5
 * pull requests into `dev` with the check rollup of their head commit), plus
 * one field PMON-M3 added: the head commit's `committedDate`, from which the
 * inbox's pr-red condition measures the time since the last push (GitHub's
 * `Commit.pushedDate` is no longer served:
 * https://docs.github.com/en/graphql/reference/objects#commit). The recorded
 * fixtures were captured before that field was added, with exactly
 * promotion-status's selection, so their pull request nodes lack it; the
 * synthetic deltas in `tests/fixtures/promotion-monitor/derived/` add it.
 */
export const REPO_FIELDS = `
  dev: ref(qualifiedName:"refs/heads/dev") { compare(headRef:"agents") { aheadBy behindBy } }
  agents: ref(qualifiedName:"refs/heads/agents") { target { oid } }
  a2d: refs(refPrefix:"refs/heads/", query:"agents-to-dev-", first:30) {
    nodes { name target { oid ... on Commit { committedDate } }
            toDev: compare(headRef:"dev") { behindBy } } }
  prs: pullRequests(baseRefName:"dev", first:5, orderBy:{field:CREATED_AT, direction:DESC}) {
    nodes { number headRefName state mergedAt url
            commits(last:1) { nodes { commit { committedDate statusCheckRollup { state } } } } } }
`;

/** An HTTP failure other than the 502 the reader recovers from. */
export class GithubGraphqlError extends Error {
  /**
   * @param {string} message
   * @param {number | null} status the HTTP status, or null for a malformed body
   */
  constructor(message, status) {
    super(message);
    this.name = 'GithubGraphqlError';
    this.status = status;
  }
}

/**
 * Split a repository spec: `name` (in {@link DEFAULT_OWNER}) or `owner/name`.
 *
 * @param {string} spec
 * @param {string} [defaultOwner]
 * @returns {{ owner: string, name: string }}
 */
export function parseRepo(spec, defaultOwner = DEFAULT_OWNER) {
  const parts = spec.split('/');
  if (parts.length > 2 || parts.some(p => p.length === 0)) {
    throw new Error(`promotion-monitor: invalid repository "${spec}" (expected name or owner/name)`);
  }
  return parts.length === 2
    ? { owner: /** @type {string} */ (parts[0]), name: /** @type {string} */ (parts[1]) }
    : { owner: defaultOwner, name: /** @type {string} */ (parts[0]) };
}

/**
 * The query and variables for one batch. The owners and names travel as
 * GraphQL variables, never spliced into the query text, so a repository name
 * cannot alter the query.
 *
 * @param {string[]} repos repository specs
 * @param {string} [defaultOwner]
 * @returns {{ query: string, variables: Record<string, string> }}
 */
export function buildQuery(repos, defaultOwner = DEFAULT_OWNER) {
  /** @type {Record<string, string>} */
  const variables = {};
  const params = [];
  const fields = [];
  repos.forEach((spec, j) => {
    const { owner, name } = parseRepo(spec, defaultOwner);
    variables[`o${j}`] = owner;
    variables[`n${j}`] = name;
    params.push(`$o${j}: String!, $n${j}: String!`);
    fields.push(`r${j}: repository(owner: $o${j}, name: $n${j}) { ${REPO_FIELDS} }`);
  });
  return { query: `query(${params.join(', ')}) {\n${fields.join('\n')}\n}`, variables };
}

/**
 * The messages GitHub attached to one alias (`errors[].path[0] === alias`),
 * e.g. NOT_FOUND for a repository or for a missing `agents` head ref.
 *
 * @param {unknown} errors
 * @param {string} alias
 * @returns {string[]}
 */
function errorsFor(errors, alias) {
  if (!Array.isArray(errors)) return [];
  return errors
    .filter(e => Array.isArray(e?.path) && e.path[0] === alias)
    .map(e => String(e.message ?? e.type ?? 'error'));
}

/**
 * @typedef {object} RepoFetch
 * @property {any} facts the GraphQL `repository` node, or null when GitHub returned none
 * @property {string[]} errors GitHub's messages for this repository (may be empty)
 */

/**
 * Create a reader.
 *
 * @param {object} opts
 * @param {string} opts.token a GitHub token (the plugin's `github_token` secret)
 * @param {typeof globalThis.fetch} [opts.fetch] the HTTP client (default: global fetch)
 * @param {string} [opts.endpoint]
 * @param {number} [opts.batch] repositories per query (default {@link DEFAULT_BATCH})
 * @param {string} [opts.defaultOwner]
 */
export function createGithubReader({
  token,
  fetch = globalThis.fetch,
  endpoint = GRAPHQL_ENDPOINT,
  batch = DEFAULT_BATCH,
  defaultOwner = DEFAULT_OWNER,
}) {
  if (typeof token !== 'string' || token.length === 0) {
    throw new Error('promotion-monitor: the github_token secret is missing');
  }
  if (!Number.isInteger(batch) || batch < 1) {
    throw new Error(`promotion-monitor: batch must be a positive integer, got ${batch}`);
  }
  if (typeof fetch !== 'function') throw new Error('promotion-monitor: no fetch available');

  /**
   * POST one batch. Resolves with the response body, or with `null` on 502.
   *
   * @param {string[]} chunk
   * @returns {Promise<{ data: Record<string, any>, errors?: unknown } | null>}
   */
  async function post(chunk) {
    const res = await fetch(endpoint, {
      method: 'POST',
      headers: {
        Authorization: `bearer ${token}`,
        'Content-Type': 'application/json',
        'User-Agent': 'agent-harbor-promotion-monitor',
      },
      body: JSON.stringify(buildQuery(chunk, defaultOwner)),
    });
    if (res.status === 502) return null;
    const text = await res.text();
    if (!res.ok) {
      throw new GithubGraphqlError(
        `GitHub GraphQL answered HTTP ${res.status}: ${text.slice(0, 200)}`,
        res.status,
      );
    }
    let body;
    try {
      body = JSON.parse(text);
    } catch {
      throw new GithubGraphqlError(`GitHub GraphQL answered a non-JSON body`, res.status);
    }
    if (!body || typeof body !== 'object' || !body.data || typeof body.data !== 'object') {
      // No `data` at all: the whole query failed (bad credentials, rate limit,
      // a syntax error). Partial failures keep `data` and are reported per repo.
      const messages = Array.isArray(body?.errors)
        ? body.errors.map((/** @type {any} */ e) => e?.message).join('; ')
        : 'no data';
      throw new GithubGraphqlError(`GitHub GraphQL query failed: ${messages}`, res.status);
    }
    return body;
  }

  return {
    /**
     * Read every repository. Returns a Map in the order of `repos`. A halved
     * batch lasts for the rest of this call; the next call starts at `batch`. A
     * repository whose single-repository query still answers 502 gets null
     * facts and an error, as promotion-status gives it no data.
     *
     * @param {string[]} repos repository specs
     * @returns {Promise<Map<string, RepoFetch>>}
     */
    async fetchRepos(repos) {
      /** @type {Map<string, RepoFetch>} */
      const out = new Map();
      let size = batch;
      let i = 0;
      while (i < repos.length) {
        const chunk = repos.slice(i, i + size);
        const body = await post(chunk);
        if (body === null && size > 1) {
          size = Math.floor(size / 2);
          continue;
        }
        chunk.forEach((repo, j) => {
          const alias = `r${j}`;
          out.set(
            repo,
            body === null
              ? { facts: null, errors: ['GitHub GraphQL answered HTTP 502'] }
              : { facts: body.data[alias] ?? null, errors: errorsFor(body.errors, alias) },
          );
        });
        i += chunk.length;
      }
      return out;
    },
  };
}
