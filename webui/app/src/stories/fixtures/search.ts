/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A stand-in for the top bar search's service (TopBarSearch `complete`): an
 * index of specs, tasks and sessions matched by the words of the query, after
 * a short delay as a server would take. `failing` makes every query fail, so
 * the stories show the error line too.
 */

import type { SearchCompletion } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';

const INDEX: SearchCompletion[] = [
  {
    id: 'specs/OAuth2.md',
    title: 'OAuth2 authentication',
    detail: 'specs/OAuth2.md · refresh-token rotation and revocation',
    kind: 'spec',
  },
  {
    id: 'specs/Inbox-Prioritization.md',
    title: 'Inbox Prioritization',
    detail: 'specs/Inbox-Prioritization.md · the next-item selector',
    kind: 'spec',
  },
  {
    id: 'specs/WebUI-Task-Details-Page.md',
    title: 'WebUI task details page',
    detail: 'specs/WebUI-Task-Details-Page.md · the instructions card',
    kind: 'spec',
  },
  {
    id: 'src/auth/refresh.ts',
    title: 'refresh.ts',
    detail: 'src/auth/refresh.ts · export async function rotateRefreshToken(',
    kind: 'code',
  },
  {
    id: 'tests/auth.test.ts',
    title: 'auth.test.ts',
    detail: 'tests/auth.test.ts · it("revokes the whole family on reuse")',
    kind: 'test',
  },
  {
    id: 'task-oauth2',
    title: 'Implement OAuth2 authentication with refresh-token rotation',
    detail: 'feature/oauth2 · running',
    kind: 'task',
  },
  {
    id: 'sess-ux-ledger',
    title: 'ux-ledger: the AREQ ledger storage',
    detail: 'agents · waiting on you',
    kind: 'session',
  },
];

export interface StandInSearchOptions {
  /** Every query fails with this message. */
  failing?: string;
  /** The answer's delay in ms (default 120). */
  delayMs?: number;
}

/** The stand-in's `complete`: the index entries containing every word of the query. */
export function createStandInSearch(
  options: StandInSearchOptions = {},
): (query: string) => Promise<SearchCompletion[]> {
  return query =>
    new Promise((resolve, reject) => {
      setTimeout(() => {
        if (options.failing) {
          reject(new Error(options.failing));
          return;
        }
        const words = query.toLowerCase().split(/\s+/).filter(Boolean);
        resolve(
          INDEX.filter(entry => {
            const text = `${entry.title} ${entry.detail ?? ''} ${entry.kind ?? ''}`.toLowerCase();
            return words.every(word => text.includes(word));
          }),
        );
      }, options.delayMs ?? 120);
    });
}
