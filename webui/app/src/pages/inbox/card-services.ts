/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the inbox page's cards reach (specs/WebUI-PRD.md, WINBOX-AREQ2 and
 * WINBOX-AREQ3): each kind's form is the component the task page (or the
 * changes sidebar) uses for it, and these are the reads and the calls behind
 * those components, per item. Every one is optional: a kind whose reads are
 * absent shows the bell list's summary and **Open session**, as before.
 *
 * The live route builds them over the REST client (`live-services.ts`); the
 * stories and the tests supply the stand-in ones (`stand-ins/inbox.tsx`).
 */

import type {
  AgentQuestionAnswer,
  ApprovalRequest,
  DomainApproval,
  FeedbackResponseItem,
  LoginRequest,
  ResolveDomainApprovalRequest,
  ResolveSudoApprovalRequest,
  SessionAgentQuestionKind,
  SessionAgentQuestionOption,
  SessionEvent,
  SudoApproval,
} from '@agent-harbor/rest-client';
import type { SessionEventSubscriber } from '@agent-harbor/webui-shared/lib/sse-manager';
import type { SessionInboxItem } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import type { ApprovalDecider } from '@agent-harbor/webui-shared/viewmodel/approval-request-vm';
import type { TerminalSocket } from '../../components/task-details/TerminalPanel';
import type { Areq } from '../../components/changes-sidebar/changes-api';

/** A blocked question as the task page's question form takes it. */
export interface InboxAgentQuestion {
  request: string;
  kind: SessionAgentQuestionKind;
  prompt: string;
  options?: SessionAgentQuestionOption[];
  /** When it was asked (ISO 8601). */
  timestamp: string;
}

/** A command's terminal, as the task page's terminal viewer attaches to it. */
export interface InboxCommandTerminal {
  wsUrl: string;
  /** A stand-in socket (a recorded terminal); absent: a WebSocket to `wsUrl`. */
  createSocket?: (url: string) => TerminalSocket;
}

/**
 * The per-kind reads and calls of a card. Each takes a session's item
 * ({@link SessionInboxItem}): an item no session raised has no form here (a
 * note is reviewed on the Notes page).
 */
export interface InboxCardServices {
  /** The blocked question or permission gate of `item`, with its options. */
  questionFor?: (item: SessionInboxItem) => Promise<InboxAgentQuestion | undefined>;
  /** Answers it (`POST /sessions/{id}/feedback/{request}/respond`). */
  answerQuestion?: (
    item: SessionInboxItem,
    request: string,
    answer: AgentQuestionAnswer,
  ) => Promise<void>;
  /**
   * The feedback request of an async feedback item, or the Manager's reframed
   * question of an item it reframed (TDP-AREQ26).
   */
  feedbackFor?: (item: SessionInboxItem) => Promise<FeedbackResponseItem | undefined>;
  /** Answers it (`POST /tasks/{id}/feedback/{feedbackId}/respond`). */
  respondToFeedback?: (
    item: SessionInboxItem,
    feedbackId: string,
    response: unknown,
  ) => Promise<void>;
  /** Withdraws an answer the agent has not read yet; absent: no Undo. */
  withdrawAnswer?: (item: SessionInboxItem) => Promise<void>;
  /** The agent's last message of an ended turn. */
  lastMessage?: (item: SessionInboxItem) => Promise<string | undefined>;
  /** Sends the session's next turn (`POST /sessions/{id}/prompt`). */
  reply?: (item: SessionInboxItem, text: string) => Promise<void>;
  /** The pending approval request of an `approval_request` item. */
  approvalRequestsFor?: (item: SessionInboxItem) => Promise<ApprovalRequest[]>;
  /** Decides it (`POST /approval-requests/{id}/decision`). */
  decideApprovalRequest?: ApprovalDecider;
  /** The pending login request of a `login_request` item. */
  loginRequestsFor?: (item: SessionInboxItem) => Promise<LoginRequest[]>;
  /** The sudo gate of a `security_approval` item. */
  sudoApprovalsFor?: (item: SessionInboxItem) => Promise<SudoApproval[]>;
  resolveSudoApproval?: (
    sessionId: string,
    requestId: number,
    request: ResolveSudoApprovalRequest,
  ) => Promise<boolean>;
  /** The egress gate of a `security_approval` item. */
  domainApprovalsFor?: (item: SessionInboxItem) => Promise<DomainApproval[]>;
  resolveDomainApproval?: (
    sessionId: string,
    requestId: number,
    request: ResolveDomainApprovalRequest,
  ) => Promise<boolean>;
  /** The AREQ of an `areq_approval` item. */
  areqFor?: (item: SessionInboxItem) => Promise<Areq | undefined>;
  /** The terminal of an `interactive_command` item (AAH-AREQ5). */
  commandTerminal?: (item: SessionInboxItem) => InboxCommandTerminal | undefined;
  /** Ctrl+C to the command. */
  interruptCommand?: (item: SessionInboxItem) => Promise<void>;
  killCommand?: (item: SessionInboxItem) => Promise<void>;
  /** Gives the command back to the agent (its monitor is told). */
  handBackCommand?: (item: SessionInboxItem) => Promise<void>;
  /** The session's latest activity, for a card's peek (WINBOX-AREQ3). */
  sessionEvents?: (sessionId: string) => Promise<SessionEvent[]>;
  /** The peek's live events; absent: the app's session stream (a story passes its stand-in). */
  subscribeToSessionEvents?: SessionEventSubscriber;
}
