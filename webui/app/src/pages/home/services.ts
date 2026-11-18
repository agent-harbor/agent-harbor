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

import type { Component } from 'solid-js';

import type {
  ConversationTurn,
  Initiative,
  ManagerConversation,
  ManagerConversationDetail,
  TreeSession,
} from './types';

export interface StartConversationRequest {
  message: string;
  /** The Manager's model for this conversation; absent for the configured one. */
  model?: string;
}

export interface HomeApi {
  /** `GET /api/v1/manager/conversations`. */
  listConversations(): Promise<ManagerConversation[]>;
  /** `GET /api/v1/manager/conversations/{id}`. */
  getConversation(id: string): Promise<ManagerConversationDetail>;
  /** `POST /api/v1/manager/conversations`. */
  startConversation(req: StartConversationRequest): Promise<ManagerConversation>;
  /** `POST /api/v1/manager/conversations/{id}/messages`. */
  sendMessage(id: string, message: string): Promise<ConversationTurn>;
  /** `POST /api/v1/manager/conversations/{id}/settle`. */
  settleConversation(id: string): Promise<ManagerConversation>;
  /** `POST /api/v1/manager/conversations/{id}/reopen`. */
  reopenConversation(id: string): Promise<ManagerConversation>;
  /** `GET /api/v1/initiatives?state=active`. */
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
  /** The reads served by the fixture because the server lacks their route. */
  mocked: () => string[];
  navigate: (path: string) => void;
  /** How often the tree and the open conversation are re-read; 0 never. */
  pollMs: number;
  /** Models the Advanced Launch Task dialog offers. */
  models?: () => string[];
  /** The changes sidebar (ux-changes); absent: an empty slot. */
  changesSidebar?: Component<{ scope: ChangesSidebarScope }>;
}
