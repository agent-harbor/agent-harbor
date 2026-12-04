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
  InboxItem,
  LoginRequest,
  ResolveDomainApprovalRequest,
  ResolveSudoApprovalRequest,
  SessionAgentQuestionKind,
  SessionAgentQuestionOption,
  SessionEvent,
  SudoApproval,
} from '@agent-harbor/rest-client';
import type { SessionEventSubscriber } from '@agent-harbor/webui-shared/lib/sse-manager';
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

export interface InboxCardServices {
  /** The blocked question or permission gate of `item`, with its options. */
  questionFor?: (item: InboxItem) => Promise<InboxAgentQuestion | undefined>;
  /** Answers it (`POST /sessions/{id}/feedback/{request}/respond`). */
  answerQuestion?: (item: InboxItem, request: string, answer: AgentQuestionAnswer) => Promise<void>;
  /**
   * The feedback request of an async feedback item, or the Manager's reframed
   * question of an item it reframed (TDP-AREQ26).
   */
  feedbackFor?: (item: InboxItem) => Promise<FeedbackResponseItem | undefined>;
  /** Answers it (`POST /tasks/{id}/feedback/{feedbackId}/respond`). */
  respondToFeedback?: (item: InboxItem, feedbackId: string, response: unknown) => Promise<void>;
  /** Withdraws an answer the agent has not read yet; absent: no Undo. */
  withdrawAnswer?: (item: InboxItem) => Promise<void>;
  /** The agent's last message of an ended turn. */
  lastMessage?: (item: InboxItem) => Promise<string | undefined>;
  /** Sends the session's next turn (`POST /sessions/{id}/prompt`). */
  reply?: (item: InboxItem, text: string) => Promise<void>;
  /** The pending approval request of an `approval_request` item. */
  approvalRequestsFor?: (item: InboxItem) => Promise<ApprovalRequest[]>;
  /** Decides it (`POST /approval-requests/{id}/decision`). */
  decideApprovalRequest?: ApprovalDecider;
  /** The pending login request of a `login_request` item. */
  loginRequestsFor?: (item: InboxItem) => Promise<LoginRequest[]>;
  /** The sudo gate of a `security_approval` item. */
  sudoApprovalsFor?: (item: InboxItem) => Promise<SudoApproval[]>;
  resolveSudoApproval?: (
    sessionId: string,
    requestId: number,
    request: ResolveSudoApprovalRequest,
  ) => Promise<boolean>;
  /** The egress gate of a `security_approval` item. */
  domainApprovalsFor?: (item: InboxItem) => Promise<DomainApproval[]>;
  resolveDomainApproval?: (
    sessionId: string,
    requestId: number,
    request: ResolveDomainApprovalRequest,
  ) => Promise<boolean>;
  /** The AREQ of an `areq_approval` item. */
  areqFor?: (item: InboxItem) => Promise<Areq | undefined>;
  /** The terminal of an `interactive_command` item (AAH-AREQ5). */
  commandTerminal?: (item: InboxItem) => InboxCommandTerminal | undefined;
  /** Ctrl+C to the command. */
  interruptCommand?: (item: InboxItem) => Promise<void>;
  killCommand?: (item: InboxItem) => Promise<void>;
  /** Gives the command back to the agent (its monitor is told). */
  handBackCommand?: (item: InboxItem) => Promise<void>;
  /** The session's latest activity, for a card's peek (WINBOX-AREQ3). */
  sessionEvents?: (sessionId: string) => Promise<SessionEvent[]>;
  /** The peek's live events; absent: the app's session stream (a story passes its stand-in). */
  subscribeToSessionEvents?: SessionEventSubscriber;
}
