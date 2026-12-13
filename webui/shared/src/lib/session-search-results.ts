// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The results model of the top bar's search box
 * (specs/Hub-Synced-Session-Search.md, HSS-AREQ7 and "The search box's
 * results"): what the box sends for a query, which kinds of item answer it,
 * and the hits they return, labelled by kind.
 *
 * The box searches every kind of item at once; a scope key of the HSS2
 * catalogue narrows it. Each kind is served by a {@link SearchSource} that
 * names the catalogue's `items` value it serves (`sessions` today; `issues`
 * and `milestones` with HSS8). Which sources a query reaches is decided from
 * the catalogue alone ({@link sourcesForQuery}), so a new kind is a new source
 * and, for a new scope, a catalogue entry: the box does not change.
 *
 * The box sends the query text in canonical form, with the terms that have an
 * error left out (the spec's "Errors": the box underlines a bad term and runs
 * the search with the valid ones); the hub's parse is authoritative.
 */

import type { SessionSearchHit, SessionSearchParams, SessionSearchResponse } from '../api.js';
import { format, t } from '../l10n';
import type { Candidate } from './history-completion.js';
import {
  SESSION_SEARCH_CATALOGUE,
  parseSessionSearchQuery,
  sessionSearchKey,
  type ParsedSessionSearchQuery,
  type SessionSearchValues,
} from './session-search-query.js';

// =============================================================================
// Hits
// =============================================================================

/** A badge of a hit: where it comes from, which host, which agent. */
export interface SearchHitBadge {
  /** What the badge says (`source`, `host`, `agent`): its `data-badge`. */
  kind: string;
  label: string;
}

/** A further link of a hit (a session's recording). */
export interface SearchHitLink {
  label: string;
  href: string;
  /** Its `data-link`. */
  kind: string;
}

/** One hit of the search box, of any kind. */
export interface SearchHit {
  /** Unique among every source's hits: `<kind>:<id>`. */
  key: string;
  /** The kind of item, as its tag says it (`session`, `issue`, `milestone`). */
  kind: string;
  title: string;
  /** The text around the match. */
  excerpt?: string;
  badges: SearchHitBadge[];
  /** The item's page: a click on the title, or Enter on the active hit, opens it. */
  href?: string;
  /** Opens the item where it has no page of its own (a file in the files view). */
  run?: () => void;
  links: SearchHitLink[];
}

// =============================================================================
// Sources and the query they receive
// =============================================================================

/** What a source is asked: the query text it sends, and the parse it came from. */
export interface SearchRequest {
  /** The valid terms in canonical form, one space apart. */
  query: string;
  parsed: ParsedSessionSearchQuery;
}

/** One kind of item the box searches. */
export interface SearchSource {
  /** Stable id (`data-source`). */
  id: string;
  /**
   * The catalogue's `items` value the source serves (`sessions`, `issues`,
   * `milestones`). A value the catalogue does not name is a page's own kind
   * (its Manager conversations, its workspace's documents): it answers only
   * free text, with no scope and no filter.
   */
  items: string;
  /** The kind's plural, as the results' group heading and the placeholder say it. */
  label: string;
  search(request: SearchRequest, signal: AbortSignal): Promise<SearchHit[]>;
}

/** The `items` values the catalogue's keys name (other than `all`). */
const CATALOGUE_ITEMS: ReadonlySet<string> = new Set(
  SESSION_SEARCH_CATALOGUE.keys.map(k => k.items).filter(items => items !== 'all'),
);

/** A parsed query and what the box sends for it. */
export interface PlannedSearch {
  parsed: ParsedSessionSearchQuery;
  /** The valid terms in canonical form, one space apart; empty when nothing is searchable. */
  query: string;
}

/**
 * What the box sends for `text`: every scope, filter and text term in
 * canonical form (a sigil or `?key:` written out), in the order typed; a
 * pending `?` and the terms with an error are left out.
 *
 * An exclusion (`-draft`) is left out too, until the hub reads the language
 * (backend work after SDS30): today's hub reads `q` as plain words, so
 * `-draft` sent there would search for `draft`, the opposite of what was
 * asked. Left out, the search finds more than was asked, never the
 * opposite (specs/Hub-Synced-Session-Search.md, "What the box sends").
 */
export function planSearch(text: string): PlannedSearch {
  const parsed = parseSessionSearchQuery(text);
  const parts: string[] = [];
  for (const term of parsed.terms) {
    if (term.type === 'scope' || term.type === 'filter') parts.push(term.canonical);
    else if (term.type === 'text') parts.push(term.text);
    // `term.type === 'exclusion'`: not sent to today's hub (above).
  }
  return { parsed, query: parts.join(' ') };
}

/**
 * The sources a parsed query reaches (HSS-AREQ7 and the catalogue's Items
 * column):
 *
 * - with a scope key, only the sources of the items its scope keys name
 *   (several scope keys are alternatives);
 * - a filter whose key applies to one kind of item (`agent:` to sessions)
 *   keeps only that kind's sources; a key of `all` items keeps every source
 *   of the catalogue's kinds;
 * - a source of a kind the catalogue does not name answers free text alone.
 */
export function sourcesForQuery(
  parsed: ParsedSessionSearchQuery,
  sources: readonly SearchSource[],
): SearchSource[] {
  const scopeItems = new Set<string>();
  const filterItems: string[] = [];
  for (const term of parsed.terms) {
    if (term.type !== 'scope' && term.type !== 'filter') continue;
    const items = sessionSearchKey(term.key)?.items;
    if (!items) continue;
    if (term.type === 'scope') scopeItems.add(items);
    else filterItems.push(items);
  }
  const narrowed = scopeItems.size > 0 || filterItems.length > 0;
  return sources.filter(source => {
    if (!CATALOGUE_ITEMS.has(source.items)) return !narrowed;
    if (scopeItems.size > 0 && !scopeItems.has(source.items)) return false;
    return filterItems.every(items => items === 'all' || items === source.items);
  });
}

/** One source's answer. */
export interface SearchGroup {
  source: SearchSource;
  hits: SearchHit[];
  /** Why the source failed; its hits are then empty. */
  error?: string;
}

/**
 * Asks every source the query reaches, at once, and returns their answers in
 * the sources' order. A source that fails does not fail the others.
 */
export async function runSearch(
  planned: PlannedSearch,
  sources: readonly SearchSource[],
  signal: AbortSignal,
): Promise<SearchGroup[]> {
  const reached = sourcesForQuery(planned.parsed, sources);
  const request: SearchRequest = { query: planned.query, parsed: planned.parsed };
  const settled = await Promise.allSettled(reached.map(source => source.search(request, signal)));
  return reached.map((source, i) => {
    const outcome = settled[i]!;
    if (outcome.status === 'fulfilled') return { source, hits: outcome.value };
    const reason: unknown = outcome.reason;
    return { source, hits: [], error: reason instanceof Error ? reason.message : String(reason) };
  });
}

// =============================================================================
// The sessions source (`GET /api/v1/search/sessions`)
// =============================================================================

/** The hits one session search asks for. */
export const SESSION_SEARCH_LIMIT = 20;

/** The `source:` value a hit's provenance says (the catalogue's enumeration). */
export function sessionHitSource(hit: SessionSearchHit): string {
  if (hit.session_kind === 'agent_native') return 'imported';
  return hit.native_session_id || hit.native_file_path ? 'imported' : 'native';
}

/** The host a hit ran on: its host name, else the executor id (`local` is the hub itself). */
export function sessionHitHost(hit: SessionSearchHit): string {
  return hit.node_hostname || hit.origin_node;
}

/** The task page of a session, as the WebUI routes it. */
export function sessionPageHref(sessionId: string): string {
  return `/tasks/${encodeURIComponent(sessionId)}`;
}

/** The recording of a session the server holds (`GET /api/v1/sessions/{id}/recording`). */
export function sessionRecordingHref(sessionId: string): string {
  return `/api/v1/sessions/${encodeURIComponent(sessionId)}/recording`;
}

/** A session search hit as a hit of the box: excerpt, badges, links. */
export function sessionSearchHit(hit: SessionSearchHit): SearchHit {
  const agent = hit.session_kind === 'agent_native' ? hit.source_agent : hit.agent_type;
  const links: SearchHitLink[] = [];
  // Only a session the server holds has a recording; a native session found
  // in place is converted when viewed (Federated-Session-Search.md §1).
  if (hit.session_kind === 'agent_harbor') {
    links.push({
      kind: 'recording',
      label: format(t({ ctx: 'noun: a link to the session recording' })`Recording`),
      href: sessionRecordingHref(hit.session_id),
    });
  }
  const excerpt = hit.matched_snippet.trim();
  return {
    key: `session:${hit.session_id}`,
    kind: 'session',
    title: hit.title.trim() || hit.session_id,
    ...(excerpt ? { excerpt } : {}),
    badges: [
      { kind: 'source', label: sessionHitSource(hit) },
      { kind: 'host', label: sessionHitHost(hit) },
      ...(agent ? [{ kind: 'agent', label: agent }] : []),
    ],
    href: sessionPageHref(hit.session_id),
    links,
  };
}

/** The search call the sessions source makes (the REST client's `searchSessions`). */
export type SearchSessionsCall = (
  params: SessionSearchParams,
  signal?: AbortSignal,
) => Promise<SessionSearchResponse>;

/**
 * The sessions source: `GET /api/v1/search/sessions?q=<query>&limit=20`,
 * the query text sent whole for the hub to parse (HSS2, "One parser").
 */
export function createSessionsSearchSource(search: SearchSessionsCall): SearchSource {
  return {
    id: 'sessions',
    items: 'sessions',
    get label() {
      return format(t({ ctx: 'search source' })`Sessions`);
    },
    search: async (request, signal) => {
      const response = await search({ q: request.query, limit: SESSION_SEARCH_LIMIT }, signal);
      return response.hits.map(sessionSearchHit);
    },
  };
}

// =============================================================================
// Values for the completion after `key:`
// =============================================================================

/** The reads the value completion makes (the REST client's). */
export interface SearchValueReads {
  listAgents?: () => Promise<{ items: { type: string }[] }>;
  listRegisteredExecutors?: () => Promise<{ items: { id: string; os?: string }[] }>;
  listRepositories?: () => Promise<{ items: { name: string; remoteUrl?: string }[] }>;
}

const unique = (candidates: Candidate[]): Candidate[] => {
  const seen = new Set<string>();
  return candidates.filter(c => {
    const key = c.value.toLowerCase();
    if (!c.value || seen.has(key)) return false;
    seen.add(key);
    return true;
  });
};

/**
 * The values the box completes after `key:`, from what the hub's existing
 * endpoints expose: `agent:` the agent types (`GET /api/v1/agents`), `host:`
 * the registered executors (`GET /api/v1/executors`), `repo:` the indexed
 * repositories (`GET /api/v1/repos`). `source:` and the other enumerations
 * come from the catalogue itself. A read that fails leaves its key without
 * values; the others still complete.
 */
export async function loadSessionSearchValues(
  reads: SearchValueReads,
): Promise<SessionSearchValues> {
  const [agents, executors, repos] = await Promise.allSettled([
    reads.listAgents?.() ?? Promise.resolve({ items: [] }),
    reads.listRegisteredExecutors?.() ?? Promise.resolve({ items: [] }),
    reads.listRepositories?.() ?? Promise.resolve({ items: [] }),
  ]);
  const values: SessionSearchValues = {};
  if (agents.status === 'fulfilled') {
    values['agent'] = unique(agents.value.items.map(a => ({ value: a.type.toLowerCase() })));
  }
  if (executors.status === 'fulfilled') {
    values['host'] = unique(
      executors.value.items.map(e => ({ value: e.id, ...(e.os ? { detail: e.os } : {}) })),
    );
  }
  if (repos.status === 'fulfilled') {
    values['repo'] = unique(
      repos.value.items.map(r => ({
        value: r.name,
        ...(r.remoteUrl ? { detail: r.remoteUrl } : {}),
      })),
    );
  }
  return values;
}

/** The box's placeholder: the kinds it searches, then "Type ? for help" (WHOME-AREQ9). */
export function searchBoxPlaceholder(sources: readonly SearchSource[]): string {
  if (sources.length === 0) return format(t`Search everything… Type ? for help`);
  const kinds = sources.map(s => s.label.toLowerCase()).join(', ');
  return format(
    t({
      comment:
        'kinds: the kinds of things searched, lower case and comma-separated (sessions, tasks)',
    })`Search ${kinds}… Type ? for help`,
  );
}

// =============================================================================
// The services a page gives the box
// =============================================================================

/** What a page needs to give the box its sessions source and its values. */
export interface SessionSearchServices {
  /** `GET /api/v1/search/sessions`. */
  searchSessions: SearchSessionsCall;
  /** The values completed after `key:` ({@link loadSessionSearchValues}). */
  values: () => Promise<SessionSearchValues>;
}

/** The REST client's reads the box makes. */
export type SessionSearchRestClient = Required<SearchValueReads> & {
  searchSessions: SearchSessionsCall;
};

/** The box's services over the REST client. */
export function createRestSessionSearchServices(
  api: SessionSearchRestClient,
): SessionSearchServices {
  return {
    searchSessions: (params, signal) => api.searchSessions(params, signal),
    values: () =>
      loadSessionSearchValues({
        listAgents: () => api.listAgents(),
        listRegisteredExecutors: () => api.listRegisteredExecutors(),
        listRepositories: () => api.listRepositories(),
      }),
  };
}
