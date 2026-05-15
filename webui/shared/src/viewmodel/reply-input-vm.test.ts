/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import type { FeedbackResponseItem } from '../api.js';
import {
  ReplyInputVM,
  buildReplyResponsePayload,
  createReplyInputSnapshot,
  quickActionsForFeedback,
  selectPendingFeedback,
} from './reply-input-vm.js';

function feedback(
  patch: Partial<FeedbackResponseItem> & Pick<FeedbackResponseItem, 'id'>,
): FeedbackResponseItem {
  return {
    id: patch.id,
    taskId: patch.taskId ?? 'task-1',
    type: patch.type ?? 'question',
    question: patch.question ?? 'Can this ship?',
    status: patch.status ?? 'pending',
    createdAt: patch.createdAt ?? '2026-05-15T10:00:00.000Z',
    updatedAt: patch.updatedAt ?? '2026-05-15T10:00:00.000Z',
    links: patch.links ?? {
      self: `/api/v1/tasks/task-1/feedback/${patch.id}`,
      respond: `/api/v1/tasks/task-1/feedback/${patch.id}/respond`,
    },
    ...(patch.sessionId !== undefined ? { sessionId: patch.sessionId } : {}),
    ...(patch.options !== undefined ? { options: patch.options } : {}),
    ...(patch.response !== undefined ? { response: patch.response } : {}),
    ...(patch.comment !== undefined ? { comment: patch.comment } : {}),
  };
}

describe('ReplyInputVM', () => {
  it('vitest_reply_input_vm: disables replies without a selected task or pending feedback', () => {
    expect(
      createReplyInputSnapshot({
        draft: 'Approved',
        mode: 'single-line',
        pendingFeedback: [feedback({ id: 'answered', status: 'answered' })],
      }),
    ).toMatchObject({
      state: 'disabled',
      enabled: false,
      placeholder: 'Select a task to reply',
    });

    expect(
      createReplyInputSnapshot({
        task: { taskId: 'task-1' },
        draft: 'Approved',
        mode: 'single-line',
        pendingFeedback: [feedback({ id: 'answered', status: 'answered' })],
      }),
    ).toMatchObject({
      state: 'disabled',
      enabled: false,
      placeholder: 'No pending feedback',
    });
  });

  it('selects the oldest pending feedback request and exposes banner copy', () => {
    const newest = feedback({ id: 'newest', createdAt: '2026-05-15T10:02:00.000Z' });
    const oldest = feedback({
      id: 'oldest',
      question: 'Approve the editor diff?',
      createdAt: '2026-05-15T10:01:00.000Z',
    });

    expect(selectPendingFeedback([newest, oldest])?.id).toBe('oldest');

    const vm = new ReplyInputVM({
      task: { taskId: 'task-1' },
      pendingFeedback: [newest, oldest],
      draft: 'Ship it',
      mode: 'single-line',
    });

    expect(vm.enabled).toBe(true);
    expect(vm.banner).toEqual({
      title: 'Feedback required',
      question: 'Approve the editor diff?',
      feedbackId: 'oldest',
      feedbackType: 'question',
    });
  });

  it('maps question text to the REST respond payload and rejects blank submissions', () => {
    const request = feedback({ id: 'question-1', type: 'question' });

    expect(buildReplyResponsePayload(request, '  Approved from editor reply overlay  ')).toEqual({
      response: { text: 'Approved from editor reply overlay' },
    });
    expect(buildReplyResponsePayload(request, '   ')).toBeUndefined();

    const vm = new ReplyInputVM({
      task: { taskId: 'task-1' },
      pendingFeedback: [request],
      draft: '   ',
      mode: 'multi-line',
    });
    expect(vm.canSubmit).toBe(false);
    expect(() => vm.responsePayload).toThrow('Response is required');
  });

  it('builds confirmation quick actions and typed confirmation comments', () => {
    const request = feedback({ id: 'confirmation-1', type: 'confirmation' });

    expect(quickActionsForFeedback(request, 'Reviewed the diff')).toEqual([
      {
        id: 'approve',
        label: 'Approve',
        response: { response: { confirmed: true }, comment: 'Reviewed the diff' },
      },
      {
        id: 'reject',
        label: 'Reject',
        response: { response: { confirmed: false }, comment: 'Reviewed the diff' },
      },
    ]);

    expect(buildReplyResponsePayload(request, 'Approved after checking the diff')).toEqual({
      response: { confirmed: true },
      comment: 'Approved after checking the diff',
    });
  });

  it('allows information acknowledgements without text and blocks unsupported options submit', () => {
    expect(buildReplyResponsePayload(feedback({ id: 'info-1', type: 'information' }), '')).toEqual({
      response: { acknowledged: true },
    });

    const optionsVm = new ReplyInputVM({
      task: { taskId: 'task-1' },
      pendingFeedback: [feedback({ id: 'options-1', type: 'options' })],
      draft: 'first-option',
      mode: 'single-line',
    });
    expect(optionsVm.enabled).toBe(true);
    expect(optionsVm.canSubmit).toBe(false);
  });
});
