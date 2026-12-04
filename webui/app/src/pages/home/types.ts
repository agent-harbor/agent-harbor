/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The REST shapes the home page reads. Manager conversations follow ux-ledger's
 * proposal v1 (specs/REST-Service/API.md § "AREQ Ledger and Manager
 * Conversations" on branch `ux-ledger`; specs/Manager-Agent.md FM-AREQ45..49),
 * which is authoritative, at v1.1 (which adds initiatives, § 3). They move to
 * `@agent-harbor/rest-client` once the server has them on `agents`.
 */

import type { Session } from '@agent-harbor/rest-client';

export type ConversationOrigin = 'operator' | 'event' | 'schedule' | 'split';
export type ConversationState = 'active' | 'settled' | 'hidden';
export type TurnAuthor = 'operator' | 'manager' | 'system';

/** `ConversationSummary`. */
export interface ConversationSummary {
  id: string;
  title: string;
  origin: ConversationOrigin;
  /** Free text from the Manager for an event or schedule origin. */
  originReason: string | null;
  /** The event an `event` conversation was started on (HOME-22); absent from older servers. */
  originEvent?: ConversationOriginEvent | null;
  /** The conversation this one was split from (FM-AREQ45). */
  splitFrom: string | null;
  state: ConversationState;
  createdAt: string;
  lastActivityAt: string;
  settledAt: string | null;
  settleNote: string | null;
  /** When a settled conversation leaves the tree. */
  hidesAt: string | null;
  /** A Manager or system turn after the operator's last read. */
  unread: boolean;
  turnCount: number;
  lastTurn: { seq: number; author: TurnAuthor; preview: string; at: string } | null;
  /** The badge's source. */
  waiting: { proposedAreqs: number; feedbackRequests?: number };
  /** Written when it expires (FM-AREQ48), Markdown. */
  summary: string | null;
  /** The live fork serving the current turn (v1.1); null while none is live. */
  currentSessionId?: string | null;
}

/** `Turn`. */
export interface Turn {
  /** 1-based, dense per conversation. */
  seq: number;
  author: TurnAuthor;
  /** Markdown. */
  text: string;
  at: string;
  /** The event fork that served a Manager turn (TDP-AREQ17). */
  forkSessionId: string | null;
}

/** `Conversation`: the summary and all its turns. */
export interface Conversation extends ConversationSummary {
  turns: Turn[];
}

/** `GET /api/v1/manager/conversations`. */
export interface ConversationList {
  items: ConversationSummary[];
  hideSettledAfterSecs: number;
}

/** A campaign's state; v1.1 names `planned`, `running`, `completed`. */
export type CampaignState = 'planned' | 'running' | 'completed' | (string & {});

/** A `.milestones.org` plan of a workspace repository (ux-ledger v1.1 § 3). */
export interface Campaign {
  /** `<repo>:<planPath>`. */
  id: string;
  title: string;
  repo: string;
  /** The milestones file, repository-relative. */
  planPath: string;
  branch: string | null;
  state: CampaignState;
  milestonesCompleted: number;
  milestonesTotal: number;
  /**
   * The plan's deliverable checkboxes, checked and in all (WHOME-AREQ8: the
   * pie counts deliverables). Absent while the server does not send them:
   * the pie then counts milestones.
   */
  deliverablesCompleted?: number;
  deliverablesTotal?: number;
  currentMilestone: string | null;
  /** The plan's `:manager:` alias (`@fm-mgr`), not a session id. */
  manager: string | null;
  /** Sessions the AREQ records name for its milestones. */
  sessionIds: string[];
}

/** The plans sharing an `:initiative:`, or one plan alone (ux-ledger v1.1 § 3). */
export interface Initiative {
  id: string;
  title: string;
  state: 'planned' | 'running' | 'completed';
  /** Undelivered AREQs whose record names this initiative. */
  undeliveredAreqs: number;
  campaigns: Campaign[];
}

/** `GET /api/v1/initiatives`. */
export interface InitiativeList {
  computedAt: string;
  items: Initiative[];
}

/** One session as the tree shows it: a node with its state and inbox badge. */
export interface TreeSession {
  id: string;
  title: string;
  status: string;
  /** Feedback requests and questions waiting on the operator. */
  inbox: number;
  agent?: string;
  parentId?: string;
  /** `observed` for sub-agents a third-party agent started for itself (FM-AREQ20). */
  kind?: 'session' | 'fork' | 'observed';
  /**
   * The handle the server sent, as sent (WSID-AREQ1): `text` is the full
   * `host:name`, `name` the name part the sidebar titles the row with
   * (operator, 2026-11-30). Absent: none is shown.
   */
  handle?: { text: string; name: string; qualifier: string; superseded: boolean };
  /**
   * Milestones done of the session's plan, when it works through one, and its
   * deliverables checked when known: its dot draws a pie (WHOME-AREQ8).
   */
  progress?: { completed: number; total: number; deliverables?: { done: number; total: number } };
  /**
   * The workspace branch the session works on (`vcs.branch`), and its
   * repository (`vcs.repo_url`, or a plan's repo name): the sidebar groups
   * live sessions under their branch.
   */
  branch?: string;
  repo?: string;
  /** Where a session with no known branch works (its mount path, else its host). */
  workdir?: string;
  /** When the session last changed (`updatedAt`): the branches' order. */
  lastActivityAt?: string;
  /**
   * The session's REST record, which the dashboard's session card draws when
   * the sidebar is wide enough for cards (WHOME-AREQ3). Absent (a fixture
   * session): the card is drawn from the fields above.
   */
  record?: Session;
}

/** Where a message from the input box goes (WHOME-AREQ4). */
export type SendTo = 'auto' | 'manager' | 'web-chat' | 'coding-task';

/**
 * The event a conversation was started on (HOME-22): what happened, where it
 * can be seen, and when. Proposed as `ConversationSummary.originEvent` (specs/
 * REST-Service/API.md § Manager Conversations); a server that sends only
 * `originReason` is shown that sentence instead.
 */
export interface ConversationOriginEvent {
  /** The event's kind as the Manager names it (`release-gate`, `ci`, `schedule`, `issue`). */
  kind: string;
  /** One line naming the event ("Release gate failed on macOS · 0.6.17"). */
  title: string;
  /** The event's source (the CI run, the issue); absent when it has no page. */
  url?: string | null;
  at?: string | null;
}

/** The conversation's questions cannot be listed: the server has no route for them yet. */
export class HomeQuestionsUnavailable extends Error {
  override name = 'HomeQuestionsUnavailable';
}

/** A record the server (or the fixture) does not have: a 404 on a record route. */
export class HomeNotFoundError extends Error {
  override name = 'HomeNotFoundError';
}

/** A refused request, with the server's problem detail (`application/problem+json`). */
export class HomeProblemError extends Error {
  override name = 'HomeProblemError';
  constructor(
    message: string,
    readonly status: number,
    readonly problem?: { type?: string; title?: string; detail?: string; [key: string]: unknown },
  ) {
    super(message);
  }
}
