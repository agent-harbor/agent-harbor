/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type {
  FeedbackResponseItem,
  FeedbackStatus,
  FeedbackType,
  RespondToFeedbackRequest,
} from '../api.js';
import {
  MockupDisclaimerError,
  requestMockupDisclaimer,
  type MockupDisclaimer,
} from './mockup-disclaimer-vm.js';

export type ReplyInputMode = 'single-line' | 'multi-line';
export type ReplyInputState = 'disabled' | 'ready' | 'submitting';

export interface ReplyInputTaskState {
  taskId?: string;
  taskTitle?: string;
  taskStatus?: string;
}

export interface ReplyInputQuickAction {
  id: 'approve' | 'reject';
  label: string;
  response: RespondToFeedbackRequest;
}

export interface ReplyInputBanner {
  title: string;
  question: string;
  feedbackId: string;
  feedbackType: FeedbackType;
  /**
   * The disclaimer of a mockup derived from the user's own product, when the
   * request shows one. A surface rendering the banner renders this with the
   * question (specs/Agent-Feedback.md § "Derived mockups").
   */
  mockupDisclaimer?: MockupDisclaimer;
  /**
   * Why the request cannot be presented: one of its mockups is marked
   * derived without its disclaimer. The banner shows this instead of the
   * question, and replying is disabled.
   */
  refusal?: string;
}

export interface ReplyInputSnapshot {
  state: ReplyInputState;
  enabled: boolean;
  placeholder: string;
  submitLabel: string;
  banner?: ReplyInputBanner;
  quickActions: ReplyInputQuickAction[];
  pendingFeedback?: FeedbackResponseItem;
  responsePayload?: RespondToFeedbackRequest;
  validationError?: string;
}

export interface ReplyInputVMArgs {
  task?: ReplyInputTaskState;
  pendingFeedback?: FeedbackResponseItem[];
  draft: string;
  mode: ReplyInputMode;
  isSubmitting?: boolean;
}

function isPending(status: FeedbackStatus | string): boolean {
  return status === 'pending';
}

function trimDraft(draft: string): string {
  return draft.trim();
}

function feedbackTypeLabel(type: FeedbackType): string {
  switch (type) {
    case 'confirmation':
      return 'Confirmation required';
    case 'information':
      return 'Acknowledgement required';
    case 'options':
      return 'Selection required';
    case 'custom_form':
      return 'Feedback required';
    case 'question':
    default:
      return 'Feedback required';
  }
}

export function selectPendingFeedback(
  requests: readonly FeedbackResponseItem[] = [],
): FeedbackResponseItem | undefined {
  return [...requests]
    .filter(request => isPending(request.status))
    .sort((left, right) => left.createdAt.localeCompare(right.createdAt))[0];
}

export function quickActionsForFeedback(
  feedback: FeedbackResponseItem | undefined,
  draft = '',
): ReplyInputQuickAction[] {
  if (!feedback || feedback.type !== 'confirmation') {
    return [];
  }

  const comment = trimDraft(draft);
  const withComment = (confirmed: boolean): RespondToFeedbackRequest => ({
    response: { confirmed },
    ...(comment.length > 0 ? { comment } : {}),
  });

  return [
    { id: 'approve', label: 'Approve', response: withComment(true) },
    { id: 'reject', label: 'Reject', response: withComment(false) },
  ];
}

export function buildReplyResponsePayload(
  feedback: FeedbackResponseItem | undefined,
  draft: string,
): RespondToFeedbackRequest | undefined {
  if (!feedback || !isPending(feedback.status)) {
    return undefined;
  }

  const text = trimDraft(draft);
  switch (feedback.type) {
    case 'question':
      return text.length > 0 ? { response: { text } } : undefined;
    case 'confirmation':
      return text.length > 0 ? { response: { confirmed: true }, comment: text } : undefined;
    case 'information':
      return { response: { acknowledged: true }, ...(text.length > 0 ? { comment: text } : {}) };
    case 'custom_form':
      return text.length > 0 ? { response: { text } } : undefined;
    case 'options':
      return undefined;
    default:
      return undefined;
  }
}

export function createReplyInputSnapshot(args: ReplyInputVMArgs): ReplyInputSnapshot {
  const feedback = selectPendingFeedback(args.pendingFeedback);
  const taskId = args.task?.taskId;
  const isSubmitting = args.isSubmitting === true;
  const payload = buildReplyResponsePayload(feedback, args.draft);
  const quickActions = quickActionsForFeedback(feedback, args.draft);

  if (!taskId) {
    return {
      state: 'disabled',
      enabled: false,
      placeholder: 'Select a task to reply',
      submitLabel: 'Send',
      quickActions: [],
      validationError: 'No task selected',
    };
  }

  if (!feedback) {
    return {
      state: 'disabled',
      enabled: false,
      placeholder: 'No pending feedback',
      submitLabel: 'Send',
      quickActions: [],
    };
  }

  const banner: ReplyInputBanner = {
    title: feedbackTypeLabel(feedback.type),
    question: feedback.question,
    feedbackId: feedback.id,
    feedbackType: feedback.type,
  };

  // A request about a mockup derived from the user's product is presented
  // with its disclaimer, or not at all.
  try {
    const mockupDisclaimer = requestMockupDisclaimer(feedback);
    if (mockupDisclaimer) banner.mockupDisclaimer = mockupDisclaimer;
  } catch (error) {
    if (!(error instanceof MockupDisclaimerError)) throw error;
    return {
      state: 'disabled',
      enabled: false,
      placeholder: 'This request cannot be shown',
      submitLabel: 'Send',
      banner: { ...banner, refusal: error.message },
      quickActions: [],
      validationError: error.message,
    };
  }

  if (isSubmitting) {
    return {
      state: 'submitting',
      enabled: false,
      placeholder: 'Sending response...',
      submitLabel: 'Sending',
      banner,
      quickActions,
      pendingFeedback: feedback,
      // Absent rather than `undefined` when there is nothing to send yet
      // (`exactOptionalPropertyTypes`, which the VS Code extension compiles
      // this module under).
      ...(payload ? { responsePayload: payload } : {}),
    };
  }

  const supportsTypedSubmit = feedback.type !== 'options';
  const placeholder =
    feedback.type === 'confirmation'
      ? 'Add an optional approval note'
      : args.mode === 'multi-line'
        ? 'Write a response'
        : 'Type a response';

  return {
    state: 'ready',
    enabled: true,
    placeholder,
    submitLabel: feedback.type === 'information' ? 'Acknowledge' : 'Send',
    banner,
    quickActions,
    pendingFeedback: feedback,
    ...(payload ? { responsePayload: payload } : {}),
    ...(!payload && supportsTypedSubmit && feedback.type !== 'information'
      ? { validationError: 'Response is required' }
      : {}),
  };
}

export class ReplyInputVM {
  readonly snapshot: ReplyInputSnapshot;

  constructor(args: ReplyInputVMArgs) {
    this.snapshot = createReplyInputSnapshot(args);
  }

  get state(): ReplyInputState {
    return this.snapshot.state;
  }

  get enabled(): boolean {
    return this.snapshot.enabled;
  }

  get banner(): ReplyInputBanner | undefined {
    return this.snapshot.banner;
  }

  get quickActions(): ReplyInputQuickAction[] {
    return this.snapshot.quickActions;
  }

  get canSubmit(): boolean {
    return this.snapshot.enabled && this.snapshot.responsePayload !== undefined;
  }

  get responsePayload(): RespondToFeedbackRequest {
    if (!this.snapshot.responsePayload) {
      throw new Error(this.snapshot.validationError ?? 'Reply response cannot be submitted');
    }
    return this.snapshot.responsePayload;
  }
}
