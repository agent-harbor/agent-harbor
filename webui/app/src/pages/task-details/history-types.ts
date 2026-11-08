/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The chat-history wire types the task details page reads, and the error a
 * refused history read becomes (specs/Encrypted-Chat-History-Database.md § 7).
 * Types only plus one error class, so the ViewModel and the View may import it.
 */

import { ApiClientError } from '@agent-harbor/rest-client';

import type { StepUpRequirement } from '../../lib/data-access';

/**
 * A history read the daemon refused. It is a failed read (TDP-AREQ12), never an
 * empty list: the sidebar keeps the last good list and shows why it is stale.
 */
export class HistoryReadRefused extends ApiClientError {
  constructor(
    status: number,
    readonly signInRequired: boolean,
    readonly stepUp: StepUpRequirement | null,
  ) {
    super('The history read was refused', status);
  }
}

export interface ChatHistorySessionItemDto {
  id: string;
  sessionKind: 'coding' | 'chat';
  provider: string;
  accountEmail?: string | null;
  profileName?: string | null;
  externalId: string;
  title: string;
  model?: string | null;
  createdAt: string;
  updatedAt: string;
  turnCount: number;
  sourceUrl?: string | null;
  recordingPath?: string | null;
  encryptedAtRest: boolean;
  snippet?: string | null;
  score?: number | null;
}

export interface ChatHistorySessionsResponseDto {
  items: ChatHistorySessionItemDto[];
  total: number;
}

export interface ChatHistoryTurnDto {
  turnIndex: number;
  role: string;
  content: string;
  timestamp?: string | null;
  model?: string | null;
  /**
   * Structured sources the turn cites (url, title, cited span / marker).
   * Untrusted and loosely typed on purpose: `CitationChips` validates it.
   */
  citations?: unknown;
}

export interface ChatHistorySessionDetailDto {
  id: string;
  sessionKind: 'coding' | 'chat';
  provider: string;
  accountEmail?: string | null;
  profileName?: string | null;
  externalId: string;
  title: string;
  model?: string | null;
  createdAt: string;
  updatedAt: string;
  turnCount: number;
  sourceUrl?: string | null;
  recordingPath?: string | null;
  encryptedAtRest: boolean;
  turns: ChatHistoryTurnDto[];
}
