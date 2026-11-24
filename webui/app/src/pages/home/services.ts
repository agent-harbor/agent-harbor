/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the home page's ViewModel may reach (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ3/4): the conversation and initiative reads and writes, navigation
 * and the changes sidebar. The live route builds them over the REST API with a
 * fixture for the routes the server does not have yet; a story or a test
 * supplies the fixture alone.
 */

import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import type { WorkspaceSidebarServices } from '../../components/sidebar/workspace-sidebar-services';
import type { NavSection } from '../../lib/nav-registry';
import type { ComposerAutocompleteService } from '@agent-harbor/webui-shared/viewmodel/autocomplete-vm';
import type { WorkspaceSwitcherServices } from '../../viewmodel/workspace-switcher-services';

import type { Conversation, ConversationSummary, Initiative, TreeSession, Turn } from './types';

export interface StartConversationRequest {
  message: string;
  /** Defaults on the server to the message's first line. */
  title?: string;
}

/** ux-ledger proposal v1, § Manager conversations; initiatives are provisional. */
export interface HomeApi {
  /** `GET /api/v1/manager/conversations` (active, and settled not yet hidden). */
  listConversations(): Promise<ConversationSummary[]>;
  /** `GET /api/v1/manager/conversations/{id}`. */
  getConversation(id: string): Promise<Conversation>;
  /** `POST /api/v1/manager/conversations`. */
  startConversation(req: StartConversationRequest): Promise<Conversation>;
  /** `POST /api/v1/manager/conversations/{id}/turns`: the operator's message. */
  postTurn(id: string, text: string): Promise<Turn>;
  /** `POST /api/v1/manager/conversations/{id}/read`. */
  markRead(id: string, seq?: number): Promise<void>;
  /** `POST /api/v1/manager/conversations/{id}/settle`; a 409 names the AREQs that wait. */
  settleConversation(id: string, note?: string): Promise<ConversationSummary>;
  /** `POST /api/v1/manager/conversations/{id}/reopen`. */
  reopenConversation(id: string): Promise<ConversationSummary>;
  /** `GET /api/v1/initiatives`; the server's default is the active ones (a running or planned campaign). */
  listInitiatives(): Promise<Initiative[]>;
  /** `GET /api/v1/sessions`, as tree nodes. */
  listSessions(): Promise<TreeSession[]>;
}

/** The changes sidebar's scope on this page (RS-AREQ10). */
export interface ChangesSidebarScope {
  kind: 'manager';
  /** The open conversation; absent on the new-conversation page. */
  conversationId?: string;
}

export interface HomeServices {
  api: HomeApi;
  /** The left sidebar's services, the same as the task page's. */
  sidebar: WorkspaceSidebarServices;
  /** The reads served by the fixture because the server lacks their route. */
  mocked: () => string[];
  /** Navigates; `state` rides in the history entry. */
  navigate: (path: string, state?: Record<string, unknown>) => void;
  /** How often the open conversation is re-read; 0 never (the sidebar polls on its own). */
  pollMs: number;
  /**
   * The composer's completion (WAC-AREQ6): production, the REST routes;
   * stories, the stand-in. Absent: no completion.
   */
  autocomplete?: ComposerAutocompleteService;
  /** Models the Advanced Launch Task dialog offers. */
  models?: () => string[];
  /**
   * The changes sidebar's reads and writes (the AREQ ledger, the Manager's
   * branches, the milestones they change); absent: the sidebar's placeholder.
   */
  changes?: ChangesApi;
  /**
   * A note the deployment puts on the page, e.g. that its ledger is a demo's
   * (`VITE_HOME_DEMO_NOTE`); absent: none.
   */
  notice?: string;
  /** The app menu's sections, as the task page's top bar shows them; absent: no menu. */
  menuSections?: () => NavSection[];
  /** The workspace switcher, the top bar's first crumb; absent: the default workspace alone. */
  workspaceSwitcher?: WorkspaceSwitcherServices;
}
