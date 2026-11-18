/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The left sidebar's stand-in services (WTA-AREQ10/11): the home fixture's
 * tree, a history list with finished coding sessions and chats that the
 * search narrows, and the plans the progress popup draws. The home page's and
 * the task page's stories inject the same stand-in, so both pages show the
 * same sidebar; the tests use it too. Stateful: a conversation started over
 * the same fixture shows in the tree on its next read.
 */

import { emptyHistoryFacets } from '@agent-harbor/webui-shared/lib/history-completion';

import { createFixtureHomeApi } from '../../pages/home/fixture-api';
import type { ChatHistorySessionItemDto } from '../../pages/task-details/history-types';
import { createSessionListStore, type ListReadResult } from '../../state/session-list-store';
import type {
  SidebarUrlQuery,
  WorkspaceSidebarServices,
  WorkspaceTreeApi,
} from './workspace-sidebar-services';
import { campaignPlan, initiativePlan, planFromCounts } from './workspace-tree';

/** The history entries the stand-in's search finds: chats and an indexed coding session. */
export function standInHistoryItems(): ChatHistorySessionItemDto[] {
  const item = (
    id: string,
    sessionKind: 'coding' | 'chat',
    provider: string,
    title: string,
    updatedAt: string,
  ): ChatHistorySessionItemDto => ({
    id,
    sessionKind,
    provider,
    externalId: id,
    title,
    createdAt: updatedAt,
    updatedAt,
    turnCount: 12,
    encryptedAtRest: sessionKind === 'chat',
  });
  return [
    item(
      'chat-inbox-triage',
      'chat',
      'claude',
      'Triage rules for the inbox',
      '2026-11-17T16:40:00Z',
    ),
    item(
      'chat-keychain',
      'chat',
      'chatgpt',
      'macOS Keychain prompts in CI',
      '2026-11-16T09:12:00Z',
    ),
    item(
      'sess-archived-rename',
      'coding',
      'codex',
      'Rename the crates to ah-*',
      '2026-11-02T11:00:00Z',
    ),
  ];
}

/** The plan titles of the stand-in's sessions that work through one. */
const SESSION_PLANS: Record<string, string[]> = {
  'sess-ux-home': [
    'WHOME1: the route',
    'WHOME2: the tree',
    'WHOME3: full-screen mode',
    'WHOME4: the input',
    'WHOME5: Send to',
    'WHOME6: the changes sidebar',
    'WHOME7: polling',
    'WHOME8: e2e',
  ],
  'sess-ux-ledger': [
    'L1: the record',
    'L2: the store',
    'L3: the REST routes',
    'L4: the TUI view',
    'L5: the WebUI view',
    'L6: migration',
  ],
  'sess-inbox': [
    'M11: priorities',
    'M12: the badge',
    'M13: Next and Prev',
    'M14: snooze',
    'M15: feedback routing',
  ],
};

export interface StandInSidebarOptions {
  /** The tree's reads; default: a fresh home fixture. */
  tree?: WorkspaceTreeApi;
  navigate?: (path: string) => void;
  /** The history search's answer for `params`; default: `standInHistoryItems()` narrowed by `q`. */
  readHistory?: (
    params: Record<string, string>,
  ) => Promise<ListReadResult<ChatHistorySessionItemDto>>;
  pollMs?: number;
  mocked?: () => string[];
  /** The page URL's `?q=` (a test's signal); absent: none. */
  urlQuery?: SidebarUrlQuery;
}

export function createStandInWorkspaceSidebarServices(
  options: StandInSidebarOptions = {},
): WorkspaceSidebarServices {
  const items = standInHistoryItems();
  const readHistory =
    options.readHistory ??
    (async (params: Record<string, string>) => {
      const q = params['q']?.toLowerCase();
      const kinds = params['kind']?.split(',');
      return {
        ok: true as const,
        items: items.filter(
          i =>
            (!q || i.title.toLowerCase().includes(q)) && (!kinds || kinds.includes(i.sessionKind)),
        ),
      };
    });
  return {
    tree: options.tree ?? createFixtureHomeApi(),
    history: {
      list: createSessionListStore(readHistory),
      facets: async () => emptyHistoryFacets(),
    },
    milestones: async target => {
      switch (target.kind) {
        case 'session': {
          const progress = target.session.progress ?? { completed: 0, total: 0 };
          const titles = SESSION_PLANS[target.session.id];
          const plan = planFromCounts({
            ...progress,
            running: target.session.status === 'running',
          });
          return titles
            ? {
                ...plan,
                milestones: plan.milestones.map((m, i) => ({ ...m, title: titles[i] ?? m.title })),
              }
            : plan;
        }
        case 'campaign':
          return campaignPlan(target.campaign);
        case 'initiative':
          return initiativePlan(target.initiative);
      }
    },
    navigate: options.navigate ?? (() => undefined),
    pollMs: options.pollMs ?? 0,
    ...(options.mocked ? { mocked: options.mocked } : {}),
    ...(options.urlQuery ? { urlQuery: options.urlQuery } : {}),
  };
}
