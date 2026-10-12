/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import { isTerminalStatus } from '@agent-harbor/sse-client';
import type { SessionEvent } from '../../../api.js';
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
    };

export class AgentQuestionLifecycle {
  private events = new Map<string, QuestionLifecycleEvent>();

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
      (event.type === 'status' && isTerminalStatus(event.status))
    ) {
      const key = JSON.stringify([
        event.type,
        this.timestampOrderKey(event)?.toString() ?? null,
        event.type === 'agent_question' ? event.request : null,
        event.type === 'status' ? event.status : null,
      ]);
      if (this.events.has(key)) return false;
      this.events.set(key, event);
      return true;
    }
    return false;
  }

  clear(): void {
    this.events.clear();
  }

  apply(timeline: ActivityTimelineVM): boolean {
    const events = [...this.events.values()].sort((a, b) => {
      const left = this.timestampOrderKey(a);
      const right = this.timestampOrderKey(b);
      if (left === right) return 0;
      if (left === null) return -1;
      if (right === null) return 1;
      return left < right ? -1 : 1;
    });
    const pending = new Set<string>();
    const resolved = new Set<string>();
    for (const event of events) {
      if (event.type === 'agent_question') {
        pending.add(event.request);
      } else {
        for (const request of pending) resolved.add(request);
        pending.clear();
      }
    }
    let changed = false;
    for (const card of timeline.cards) {
      if (card.type !== 'agent-question') continue;
      const content = card.content as Record<string, unknown>;
      if (resolved.has(content['request'] as string) && content['answered'] !== true) {
        timeline.updateCard({ ...card, content: { ...content, answered: true } });
        changed = true;
      }
    }
    return changed;
  }
}
