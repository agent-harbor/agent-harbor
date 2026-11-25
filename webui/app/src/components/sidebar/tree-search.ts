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
        detail: 'Manager conversation',
        kind: 'conversation',
      })),
    ...sessions
      .filter(session => matches(`${session.title} ${session.id}`))
      .map(session => ({
        id: `/tasks/${encodeURIComponent(session.id)}`,
        title: session.title,
        detail: `${session.id} · ${session.status}`,
        kind: 'session',
      })),
  ].slice(0, 8);
}
