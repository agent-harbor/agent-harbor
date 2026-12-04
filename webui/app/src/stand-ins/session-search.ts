/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A stand-in for the top bar search box's services (`SessionSearchServices`,
 * specs/Hub-Synced-Session-Search.md, HSS4): `GET /api/v1/search/sessions`
 * over a few invented sessions, and the values the box completes after
 * `agent:`, `host:` and `repo:`.
 *
 * The hub's parse of the query is authoritative and is backend work that
 * waits for SDS30; this stand-in reads just enough of the query for the
 * stories and the tests to react to it: `agent:`, `host:` and `source:`
 * filters (with `-` negation and comma alternatives), scope keys, and the
 * other words matched against the title and the snippet. It is not a second
 * implementation of the language and does not pretend to be.
 */

import type {
  AgentHarborSessionSearchHit,
  SessionSearchParams,
  SessionSearchResponse,
} from '@agent-harbor/rest-client';
import {
  planSearch,
  sessionHitSource,
  type SessionSearchServices,
} from '@agent-harbor/webui-shared/lib/session-search-results';
import type { SessionSearchValues } from '@agent-harbor/webui-shared/lib/session-search-query';

/** The invented sessions the stand-in index holds. */
export const STAND_IN_SESSION_HITS: AgentHarborSessionSearchHit[] = [
  {
    session_kind: 'agent_harbor',
    session_id: 'sess-flaky-login',
    task_id: 'task-flaky-login',
    title: 'Fix the flaky login test',
    origin_node: 'exec-gpu',
    agent_type: 'codex',
    created_at: '2026-11-30T09:00:00Z',
    updated_at: '2026-11-30T10:00:00Z',
    matched_snippet: 'the login test is flaky on CI: it races the session cookie',
    score: 0.82,
    has_filesystem_snapshots: true,
  },
  {
    session_kind: 'agent_harbor',
    session_id: 'sess-oauth-refresh',
    task_id: 'task-oauth',
    title: 'Implement OAuth2 refresh-token rotation',
    origin_node: 'exec-gpu',
    agent_type: 'claude-code',
    created_at: '2026-11-28T09:00:00Z',
    updated_at: '2026-11-29T16:00:00Z',
    matched_snippet: 'rotate the refresh token on every use and revoke the family on reuse',
    score: 0.64,
    has_filesystem_snapshots: true,
  },
  {
    session_kind: 'agent_harbor',
    session_id: 'sess-imported-notes',
    title: 'Release notes for the login fix',
    origin_node: 'exec-home',
    node_hostname: 'home-pc',
    native_session_id: 'b2c1-native',
    native_file_path: '~/.claude/projects/notes/b2c1.jsonl',
    agent_type: 'claude-code',
    created_at: '2026-11-20T09:00:00Z',
    updated_at: '2026-11-21T08:00:00Z',
    matched_snippet: 'draft the release notes for the flaky login fix',
    score: 0.41,
    has_filesystem_snapshots: false,
  },
];

/** The values the stand-in completes after `key:`. */
export const STAND_IN_SESSION_SEARCH_VALUES: SessionSearchValues = {
  agent: [{ value: 'claude-code' }, { value: 'codex' }],
  host: [
    { value: 'exec-gpu', detail: 'linux' },
    { value: 'home-pc', detail: 'windows' },
  ],
  repo: [{ value: 'agent-harbor', detail: 'https://example.test/agent-harbor.git' }],
};

export interface StandInSessionSearchOptions {
  /** Every search fails with this message. */
  failing?: string;
  /** Searches never answer (the loading state). */
  pending?: boolean;
  /** The answer's delay in ms (default 120). */
  delayMs?: number;
  /** The searches made, in order (the parameters the box sent). */
  sent?: SessionSearchParams[];
}

/** Whether a hit passes the query's filters and words, as the stand-in reads them. */
function matches(hit: AgentHarborSessionSearchHit, q: string): boolean {
  const fields: Record<string, string> = {
    agent: hit.agent_type,
    host: hit.node_hostname ?? hit.origin_node,
    source: sessionHitSource(hit),
  };
  for (const term of planSearch(q).parsed.terms) {
    if (term.type === 'filter') {
      const field = fields[term.key];
      if (field === undefined) continue;
      const hasValue = term.values.some(v => v.toLowerCase() === field.toLowerCase());
      if (hasValue === term.negated) return false;
    } else if (term.type === 'text' || (term.type === 'scope' && term.term)) {
      const word = (term.type === 'text' ? term.term : term.term!).text.toLowerCase();
      const scoped = term.type === 'scope' && term.key === 'title' ? hit.title : null;
      const haystack = (scoped ?? `${hit.title} ${hit.matched_snippet}`).toLowerCase();
      if (!haystack.includes(word)) return false;
    }
  }
  return true;
}

/** The stand-in services: the invented index, after a short delay as a hub would take. */
export function createStandInSessionSearch(
  options: StandInSessionSearchOptions = {},
): SessionSearchServices {
  return {
    searchSessions: (params, signal) =>
      new Promise<SessionSearchResponse>((resolve, reject) => {
        options.sent?.push(params);
        if (options.pending) return;
        const timer = setTimeout(() => {
          if (options.failing) {
            reject(new Error(options.failing));
            return;
          }
          const hits = STAND_IN_SESSION_HITS.filter(hit => matches(hit, params.q)).slice(
            0,
            params.limit ?? 20,
          );
          resolve({ query: params.q, hits, total_hits: hits.length, elapsed_ms: 4 });
        }, options.delayMs ?? 120);
        signal?.addEventListener('abort', () => clearTimeout(timer));
      }),
    values: async () => STAND_IN_SESSION_SEARCH_VALUES,
  };
}
