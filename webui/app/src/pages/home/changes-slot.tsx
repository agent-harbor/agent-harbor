/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's right column (specs/WebUI-PRD.md, WHOME-AREQ6): ux-changes'
 * changes sidebar (specs/Task-Details-Review-Sidebar.md RS-AREQ9..RS-AREQ15) in
 * the Manager-conversation scope, its links opening the home page's own
 * conversations and the task pages.
 */

import type { Component } from 'solid-js';

import { ChangesSidebar } from '../../components/changes-sidebar/ChangesSidebar';
import { resolveChangesApi } from '../../components/changes-sidebar/changes-client';
import { conversationPath } from './config';
import type { ChangesSidebarScope } from './services';

export function createChangesSidebarSlot(
  navigate: (path: string) => void,
): Component<{ scope: ChangesSidebarScope }> {
  // One client per tab, as the home API: `?mock=1|0` picks the sidebar's mock or its REST client.
  const api = resolveChangesApi(typeof window !== 'undefined' ? window.location.search : '');
  return props => (
    <ChangesSidebar
      api={api}
      scope={props.scope}
      onOpenConversation={id => navigate(conversationPath(id))}
      onOpenSession={id => navigate(`/tasks/${encodeURIComponent(id)}`)}
      class="min-h-0 flex-1"
    />
  );
}
