/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import { isTerminalStatus } from '@agent-harbor/sse-client';
import type { SessionEvent, SessionAgentQuestionEvent } from '../../../api.js';
import type { ActivityTimelineVM } from '../../../viewmodel/activity-timeline-vm.js';

/**
 * Reconcile blocking questions across REST history and live SSE. Keep only
 * question lifecycle events so a resume arriving before history can still
 * retire its question. Stable timestamp ordering preserves same-tick stream
 * order, and deduplication prevents REST/SSE replay from reopening a question.
 */
// The REST client's event union omits session_resumed even though the SSE
// transport forwards it. Keep this wire shape local to question reconciliation
// until the client contract catches up:
// issues/2026-10-12-rest-client-session-event-union-omits-session-resumed.org.
type QuestionLifecycleEvent =
  | SessionEvent
  | {
      type: 'session_resumed';
      timestamp?: number | string;
      deliverer?: string;
    };

export class AgentQuestionLifecycle {
  private events = new Map<string, { event: QuestionLifecycleEvent; order: bigint | null }>();
  private watermark: bigint | null = null;
  private undatedSequence = 0;

  constructor(
    private readonly timestampOrderKey: (event: {
      ts?: unknown;
      timestamp?: unknown;
    }) => bigint | null,
  ) {}

  observe(event: QuestionLifecycleEvent): boolean {
    if (
      event.type === 'agent_question' ||
      event.type === 'session_resumed' ||
      // A final status retires a question; `stopped` and `interrupted` do
      // not: a session that stops or loses its execution (goes dormant) on a
      // question is answered from its page, which resumes it
      // (specs/Agent-Question-Automation.md § "Human Fallback: Inline Card +
      // Inbox-on-Stop"; the server's inbox fold agrees).
      (event.type === 'status' &&
        isTerminalStatus(event.status) &&
        event.status !== 'stopped' &&
        event.status !== 'interrupted')
    ) {
      const timestamp = this.timestampOrderKey(event);
      if (timestamp !== null && (this.watermark === null || timestamp > this.watermark)) {
        this.watermark = timestamp;
      }
      // Without a timestamp a resume has no semantic replay identity. Keep
      // each arrival and place it after the dated events already observed.
      const undatedResume = timestamp === null && event.type !== 'agent_question';
      const key = JSON.stringify([
        event.type,
        timestamp?.toString() ?? (undatedResume ? ++this.undatedSequence : null),
        event.type === 'agent_question' ? event.request : null,
        event.type === 'status' ? event.status : null,
      ]);
      if (this.events.has(key)) return false;
      this.events.set(key, { event, order: undatedResume ? this.watermark : timestamp });
      return true;
    }
    return false;
  }

  clear(): void {
    this.events.clear();
    this.watermark = null;
    this.undatedSequence = 0;
  }

  private reconcile() {
    const events = [...this.events.values()].sort((a, b) => {
      const left = a.order;
      const right = b.order;
      if (left === right) return 0;
      if (left === null) return -1;
      if (right === null) return 1;
      return left < right ? -1 : 1;
    });
    const pending = new Map<string, SessionAgentQuestionEvent>();
    const resolved = new Set<string>();
    const confirmed = new Set<string>();
    for (const { event } of events) {
      if (event.type === 'agent_question') {
        pending.set(event.request, event);
      } else {
        for (const request of pending.keys()) {
          resolved.add(request);
          if (event.type === 'session_resumed' && event.deliverer === 'human')
            confirmed.add(request);
        }
        pending.clear();
      }
    }
    return { pending, resolved, confirmed };
  }

  pendingQuestions(): SessionAgentQuestionEvent[] {
    return [...this.reconcile().pending.values()];
  }

  apply(timeline: ActivityTimelineVM): boolean {
    const { resolved, confirmed } = this.reconcile();
    let changed = false;
    for (const card of timeline.cards) {
      if (card.type !== 'agent-question') continue;
      const content = card.content as Record<string, unknown>;
      if (resolved.has(content['request'] as string) && content['answered'] !== true) {
        timeline.updateCard({
          ...card,
          content: {
            ...content,
            answered: true,
            answerConfirmed: confirmed.has(content['request'] as string),
            answer: confirmed.has(content['request'] as string)
              ? content['submittedAnswer']
              : undefined,
          },
        });
        changed = true;
      }
    }
    return changed;
  }
}
