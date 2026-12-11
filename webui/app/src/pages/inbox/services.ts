/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the inbox page's ViewModel may reach (specs/WebUI-PRD.md,
 * WINBOX-AREQ1; specs/WebUI-Testing-Architecture.md, WTA-AREQ3/4): the inbox's
 * read, opening an item's page, a budget pause's approval, the focused
 * session's changes for the right sidebar, and the browse page's shell. The
 * live route builds them over the REST client and the app's inbox; a story or
 * a test supplies the stand-in ones (`stand-ins/inbox.tsx`).
 */

import type {
  ApproveBudgetRequest,
  ApproveBudgetResponse,
  InboxItem,
  InboxResponse,
} from '@agent-harbor/rest-client';

import type { BrowseShellServices } from '../../components/browse-page/browse-shell-vm';
import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import type { InboxCardServices } from './card-services';

export interface InboxPageServices extends BrowseShellServices {
  /** `GET /api/v1/inbox` in the page's scope: the server's order (API.md § Inbox). */
  readInbox(): Promise<InboxResponse>;
  /**
   * Opens the item's session page, as the bell's list does (the app's inbox
   * then has it on screen, so Next and Prev walk on from it).
   */
  openItem(item: InboxItem): void;
  /** Approves a budget pause's top-up (the bell's list offers the same); absent: not offered. */
  approveBudget?: (
    sessionId: string,
    request: ApproveBudgetRequest,
  ) => Promise<ApproveBudgetResponse>;
  /** The changes sidebar's reads, for the focused item's session (its branch scope). */
  changes: ChangesApi;
  /** The page's URL query beside `item` (the request scope: `org_id`, `project_id`). */
  scopeQuery?: () => Record<string, string>;
  /** The cards' per-kind reads and calls (WINBOX-AREQ2/3); absent: summary cards. */
  cards?: InboxCardServices;
  /** The viewer's remembered settings (`localStorage`); absent: nothing is remembered. */
  storage?: Pick<Storage, 'getItem' | 'setItem'>;
  /** This browser's now (ms); default `Date.now`. */
  now?: () => number;
  /** Whether the document is hidden; default `document.visibilityState`. */
  isHidden?: () => boolean;
}
