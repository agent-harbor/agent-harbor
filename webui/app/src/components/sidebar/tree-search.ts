/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The top bar search's completions on the pages that carry the left sidebar
 * (the home and conversation pages, WHOME-AREQ7; the workspace index page):
 * the Manager conversations and the sessions whose titles hold every word of
 * the query, read through the sidebar's tree API, conversations first, each
 * opening its own page.
 */

import type { SearchCompletion } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { sessionStatusLabel } from '~/lib/session-status-label';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import {
  createSessionsSearchSource,
  type SearchSource,
  type SessionSearchServices,
} from '@agent-harbor/webui-shared/lib/session-search-results';

import { conversationPath } from '../../pages/home/config';
import type { WorkspaceTreeApi } from './workspace-sidebar-services';

export async function treeSearchCompletions(
  tree: Pick<WorkspaceTreeApi, 'listConversations' | 'listSessions'>,
  query: string,
): Promise<SearchCompletion[]> {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return [];
  const matches = (text: string) => words.every(word => text.toLowerCase().includes(word));
  const [conversations, sessions] = await Promise.all([
    tree.listConversations(),
    tree.listSessions(),
  ]);
  return [
    ...conversations
      .filter(conversation => matches(conversation.title))
      .map(conversation => ({
        id: conversationPath(conversation.id),
        title: conversation.title,
        detail: format(t`Manager conversation`),
        kind: 'conversation',
      })),
    ...sessions
      .filter(session => matches(`${session.title} ${session.id}`))
      .map(session => ({
        id: `/tasks/${encodeURIComponent(session.id)}`,
        title: session.title,
        detail: `${session.id} · ${sessionStatusLabel(session.status)}`,
        kind: 'session',
      })),
  ].slice(0, 8);
}

/**
 * The search box's source of Manager conversations (its page's own kind,
 * `lib/session-search-results.ts`): the conversations of the tree whose
 * titles hold every word of the query, each opening its page. Sessions come
 * from the hub's session search, so the tree's sessions are not listed again.
 * A kind the HSS2 catalogue does not name answers free text alone.
 */
export function createConversationsSearchSource(
  tree: Pick<WorkspaceTreeApi, 'listConversations' | 'listSessions'>,
): SearchSource {
  return {
    id: 'conversations',
    items: 'conversations',
    // Read at render time, so the label follows the current locale.
    get label() {
      return format(t`Conversations`);
    },
    search: async request => {
      const completions = await treeSearchCompletions(tree, request.query);
      return completions
        .filter(completion => completion.kind === 'conversation')
        .map(completion => ({
          key: `conversation:${completion.id}`,
          kind: 'conversation',
          title: completion.title,
          badges: [],
          href: completion.id,
          links: [],
        }));
    },
  };
}

/**
 * The search box's kinds of item on every page of the shell's tree (the shell
 * bar, the home and conversation pages, the workspace index;
 * specs/Hub-Synced-Session-Search.md, "The search box (HSS4)"): the hub's
 * sessions through `search` (absent: none), then the tree's Manager
 * conversations, which answer free text alone.
 */
export function treeSearchBoxSources(
  tree: Pick<WorkspaceTreeApi, 'listConversations' | 'listSessions'>,
  search: SessionSearchServices | undefined,
): SearchSource[] {
  return [
    ...(search ? [createSessionsSearchSource(search.searchSessions)] : []),
    createConversationsSearchSource(tree),
  ];
}
