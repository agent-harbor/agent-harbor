// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests of the search box's results model (HSS-AREQ7). The sources here are
// in-test functions standing in for the hub's routes: what is under test is
// which sources a query reaches, what each is sent and how its answer becomes
// hits, all pure logic over the real catalogue. The REST client's request
// itself is tested in js-libs/rest-client (client.test.ts), and the box against
// the page's real routes (stubbed) in the Playwright spec session-search-box.

import { describe, expect, it } from 'vitest';

import type { SessionSearchHit, SessionSearchParams } from '../api';
import {
  SESSION_SEARCH_LIMIT,
  createSessionsSearchSource,
  loadSessionSearchValues,
  planSearch,
  runSearch,
  searchBoxPlaceholder,
  sessionSearchHit,
  sourcesForQuery,
  type SearchHit,
  type SearchSource,
} from './session-search-results';

/** A source answering one hit naming what it was sent. */
function source(id: string, items: string, label = id): SearchSource {
  return {
    id,
    items,
    label,
    search: async request => [
      { key: `${id}:1`, kind: id, title: request.query, badges: [], links: [] } as SearchHit,
    ],
  };
}

const sessions = source('sessions', 'sessions', 'Sessions');
const issues = source('issues', 'issues', 'Issues');
const milestones = source('milestones', 'milestones', 'Milestones');
const docs = source('docs', 'documents', 'Docs');
const all = [sessions, issues, milestones, docs];
const reached = (text: string) => sourcesForQuery(planSearch(text).parsed, all).map(s => s.id);

describe('planSearch: what the box sends', () => {
  it('sends the canonical form: ?key: and sigils written out, a pending ? dropped', () => {
    expect(planSearch('?host:x').query).toBe('host:x');
    expect(planSearch('host:x').query).toBe('host:x');
    expect(planSearch('@codex #main flaky ?').query).toBe('agent:codex branch:main flaky');
    expect(planSearch('title:"flaky test"  -host:home-pc').query).toBe(
      'title:"flaky test" -host:home-pc',
    );
  });

  it('leaves out the terms with an error and keeps the valid ones', () => {
    expect(planSearch('flaky foo:bar fix.*test agent:').query).toBe('flaky');
    expect(planSearch('foo:bar').query).toBe('');
    expect(planSearch('').query).toBe('');
  });

  // Today's hub reads q as plain words: `-draft` sent there would search for
  // `draft`, the opposite of the exclusion, so the box never sends it.
  it('never sends an exclusion to the hub as a word', () => {
    expect(planSearch('flaky -draft').query).toBe('flaky');
    expect(planSearch('@codex -"wip commit" retry -migrat*').query).toBe('agent:codex retry');
    expect(planSearch('-draft').query).toBe('');
  });
});

describe('sourcesForQuery: which kinds a query reaches', () => {
  it('reaches every kind with no scope and no filter', () => {
    expect(reached('flaky')).toEqual(['sessions', 'issues', 'milestones', 'docs']);
  });

  it('narrows to the scope keys’ kinds; several scopes are alternatives', () => {
    expect(reached('title:flaky')).toEqual(['sessions']);
    expect(reached('content: timeout')).toEqual(['sessions']);
    expect(reached('issue: flaky')).toEqual(['issues']);
    expect(reached('title: issue: flaky')).toEqual(['sessions', 'issues']);
  });

  it('keeps only the kind a filter applies to; an `all` key keeps every catalogue kind', () => {
    expect(reached('agent:codex flaky')).toEqual(['sessions']);
    expect(reached('repo:agent-harbor flaky')).toEqual(['sessions', 'issues', 'milestones']);
    expect(reached('after:7d')).toEqual(['sessions', 'issues', 'milestones']);
    expect(reached('issue: agent:codex')).toEqual([]);
  });

  it('asks a page’s own kind only free text', () => {
    expect(reached('since:7d flaky')).not.toContain('docs');
    expect(reached('title:x')).not.toContain('docs');
    // An invalid term is not a filter: it is left out, and free text remains.
    expect(reached('foo:bar flaky')).toContain('docs');
  });
});

describe('runSearch', () => {
  it('asks each reached source the canonical query, in order, and keeps a failure to its group', async () => {
    const failing: SearchSource = {
      ...issues,
      search: async () => {
        throw new Error('the workspace index is rebuilding');
      },
    };
    const groups = await runSearch(
      planSearch('?repo:ah flaky'),
      [sessions, failing, docs],
      new AbortController().signal,
    );
    expect(groups.map(g => [g.source.id, g.hits.map(h => h.title), g.error])).toEqual([
      ['sessions', ['repo:ah flaky'], undefined],
      ['issues', [], 'the workspace index is rebuilding'],
    ]);
  });
});

const harborHit: SessionSearchHit = {
  session_kind: 'agent_harbor',
  session_id: '01J-codex-flaky',
  task_id: 'task-1',
  title: 'Fix the flaky login test',
  origin_node: 'exec-7',
  origin_server: null,
  agent_type: 'codex',
  created_at: '2026-11-30T09:00:00Z',
  updated_at: '2026-11-30T10:00:00Z',
  matched_snippet: '  the login test is flaky on CI  ',
  score: 0.8,
  has_filesystem_snapshots: true,
};

describe('session hits', () => {
  it('carry the excerpt, the source, host and agent badges, and links to the session and its recording', () => {
    expect(sessionSearchHit(harborHit)).toEqual({
      key: 'session:01J-codex-flaky',
      kind: 'session',
      title: 'Fix the flaky login test',
      excerpt: 'the login test is flaky on CI',
      badges: [
        { kind: 'source', label: 'native' },
        { kind: 'host', label: 'exec-7' },
        { kind: 'agent', label: 'codex' },
      ],
      href: '/tasks/01J-codex-flaky',
      links: [
        {
          kind: 'recording',
          label: 'Recording',
          href: '/api/v1/sessions/01J-codex-flaky/recording',
        },
      ],
    });
  });

  it('say imported, and the host name, for an imported session', () => {
    const hit = sessionSearchHit({
      ...harborHit,
      native_session_id: 'abc',
      node_hostname: 'home-pc',
      title: ' ',
      matched_snippet: '',
    });
    expect(hit.badges.slice(0, 2)).toEqual([
      { kind: 'source', label: 'imported' },
      { kind: 'host', label: 'home-pc' },
    ]);
    expect(hit.title).toBe('01J-codex-flaky');
    expect(hit.excerpt).toBeUndefined();
  });

  it('give a native session found in place no recording link', () => {
    const hit = sessionSearchHit({
      session_kind: 'agent_native',
      session_id: 'n1',
      source_agent: 'claude-code',
      title: 'Native',
      origin_node: 'exec-2',
      node_hostname: 'm4',
      native_file_path: '/x.jsonl',
      updated_at: '2026-11-30T10:00:00Z',
      matched_snippet: 'x',
      score: 0.1,
      has_filesystem_snapshots: false,
      resumable: true,
      forkable: true,
    });
    expect(hit.links).toEqual([]);
    expect(hit.badges).toContainEqual({ kind: 'agent', label: 'claude-code' });
  });

  it('come from GET /api/v1/search/sessions with q and the limit', async () => {
    const sent: SessionSearchParams[] = [];
    const sessionsSource = createSessionsSearchSource(async params => {
      sent.push(params);
      return { query: params.q, hits: [harborHit], total_hits: 1, elapsed_ms: 1 };
    });
    const hits = await sessionsSource.search(
      { query: 'agent:codex flaky', parsed: planSearch('agent:codex flaky').parsed },
      new AbortController().signal,
    );
    expect(sent).toEqual([{ q: 'agent:codex flaky', limit: SESSION_SEARCH_LIMIT }]);
    expect(hits.map(h => h.key)).toEqual(['session:01J-codex-flaky']);
  });
});

describe('value completion and the placeholder', () => {
  it('reads agents, hosts and repositories, keeping the keys whose read worked', async () => {
    const values = await loadSessionSearchValues({
      listAgents: async () => ({
        items: [{ type: 'Codex' }, { type: 'claude-code' }, { type: 'codex' }],
      }),
      listRegisteredExecutors: async () => {
        throw new Error('403 not entitled');
      },
      listRepositories: async () => ({
        items: [{ name: 'agent-harbor', remoteUrl: 'https://example.test/ah.git' }],
      }),
    });
    expect(values).toEqual({
      agent: [{ value: 'codex' }, { value: 'claude-code' }],
      repo: [{ value: 'agent-harbor', detail: 'https://example.test/ah.git' }],
    });
  });

  it('ends with "Type ? for help" and names the kinds searched', () => {
    expect(searchBoxPlaceholder([sessions])).toBe('Search sessions… Type ? for help');
    expect(searchBoxPlaceholder([sessions, docs])).toBe('Search sessions, docs… Type ? for help');
    expect(searchBoxPlaceholder([])).toMatch(/Type \? for help$/);
  });
});
