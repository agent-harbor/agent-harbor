/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The REST shapes the home page reads. Manager conversations are
 * specs/Manager-Agent.md § Manager Conversations (FM-AREQ45..FM-AREQ49,
 * `GET /api/v1/manager/conversations`); initiatives with their campaigns serve
 * WHOME-AREQ2. They follow the proposal in `ux-home-questions.md` (P1) until
 * the server lands them, then move to `@agent-harbor/rest-client`.
 */

export type ConversationOrigin = 'operator' | 'event' | 'schedule' | 'split';
export type ConversationState = 'active' | 'settled' | 'hidden';

export interface ManagerConversation {
  id: string;
  title: string;
  origin: ConversationOrigin;
  /** The conversation this one was split from (FM-AREQ45). */
  split_from?: string;
  state: ConversationState;
  created_at: string;
  last_activity_at: string;
  settled_at?: string;
  /** Turns the operator has not seen. */
  unread: boolean;
  /** Proposed AREQs from this conversation waiting on the operator. */
  waiting_areqs: number;
  /** Open feedback requests waiting on the operator. */
  waiting_feedback: number;
  /** The fork serving the current turn, while one is live (TDP-AREQ17). */
  current_session_id?: string;
}

export type TurnRole = 'operator' | 'manager' | 'system';

export interface ConversationTurn {
  id: string;
  role: TurnRole;
  /** Markdown. */
  text: string;
  at: string;
  /** The event fork that served the turn. */
  session_id?: string;
}

export interface ManagerConversationDetail extends ManagerConversation {
  turns: ConversationTurn[];
}

export type CampaignState = 'planned' | 'running' | 'waiting' | 'stalled' | 'completed';

export interface Campaign {
  id: string;
  title: string;
  /** The milestones file, repository-relative. */
  plan_path: string;
  state: CampaignState;
  milestones_completed: number;
  milestones_total: number;
  current_milestone?: string;
  /** The campaign's manager session, when it has one. */
  manager_session_id?: string;
  /** Sessions working on the campaign. */
  session_ids: string[];
}

export interface Initiative {
  id: string;
  title: string;
  state: 'active' | 'paused' | 'done';
  branch?: string;
  campaigns: Campaign[];
}

/** One session as the tree shows it: a node with its state and inbox badge. */
export interface TreeSession {
  id: string;
  title: string;
  status: string;
  /** Feedback requests and questions waiting on the operator. */
  inbox: number;
  agent?: string;
  parent_id?: string;
  /** `observed` for sub-agents a third-party agent started for itself (FM-AREQ20). */
  kind?: 'session' | 'fork' | 'observed';
}

/** Where a message from the input box goes (WHOME-AREQ4). */
export type SendTo = 'auto' | 'manager' | 'web-chat' | 'coding-task';
