/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import { useSession } from '../../contexts/SessionContext';
import { apiClient, type SessionEvent } from '../../lib/api';
import { subscribeToSession } from '../../lib/sse-manager';
import { sessionEventTimestampOrderKey } from '../../hooks/useActivityTimeline';
import { AgentQuestionLifecycle } from '@agent-harbor/webui-shared/components/task-details/cards/agent-question-lifecycle';
import { AgentQuestionCard } from '@agent-harbor/webui-shared/components/task-details/cards/AgentQuestionCard';
import { InputRequiredIndicator } from './InputRequiredIndicator';

/** Header entry point for unanswered blocking questions on dormant sessions. */
export function AgentQuestionInbox() {
  const sessions = useSession();
  const [open, setOpen] = createSignal(false);
  const dormant = createMemo(() =>
    (sessions.sessionsData().items ?? []).filter(session =>
      ['paused', 'stopped', 'waiting_for_input'].includes(session.status),
    ),
  );
  const lifecycles = new Map<string, AgentQuestionLifecycle>();
  const subscriptions = new Map<string, () => void>();
  const [version, setVersion] = createSignal(0);
  createEffect(() => {
    const current = dormant();
    const ids = new Set(current.map(session => session.id));
    for (const [id, unsubscribe] of subscriptions) {
      if (!ids.has(id)) {
        unsubscribe();
        subscriptions.delete(id);
        lifecycles.delete(id);
      }
    }
    for (const session of current) {
      if (subscriptions.has(session.id)) continue;
      const lifecycle = new AgentQuestionLifecycle(sessionEventTimestampOrderKey);
      lifecycles.set(session.id, lifecycle);
      const observe = (event: SessionEvent) => {
        // A stopped session is precisely the inbox's dormant answer path;
        // final completion/failure still retires the question normally.
        if (event.type === 'status' && event.status === 'stopped') return;
        if (lifecycle.observe(event)) setVersion(value => value + 1);
      };
      for (const event of session.recent_events ?? []) {
        if (typeof event['type'] === 'string') observe(event as SessionEvent);
      }
      // Session list responses need not carry events. Replay the recorded SSE
      // stream, including resumes, so the inbox works after a page reload.
      subscriptions.set(session.id, subscribeToSession(session.id, observe));
    }
    setVersion(value => value + 1);
  });
  onCleanup(() => {
    for (const unsubscribe of subscriptions.values()) unsubscribe();
  });
  const questions = createMemo(() => {
    version();
    return dormant().flatMap(session =>
      (lifecycles.get(session.id)?.pendingQuestions() ?? []).map(question => ({
        sessionId: session.id,
        title: session.prompt || session.id,
        question,
      })),
    );
  });

  return (
    <>
      <InputRequiredIndicator
        blockedCount={questions().length}
        feedbackCount={0}
        isWatching={false}
        onToggleWatching={() => {}}
        onOpenModal={() => setOpen(true)}
      />
      <Show when={open()}>
        <dialog
          aria-label="Input required"
          ref={element =>
            queueMicrotask(() => {
              if (element.isConnected) element.showModal();
            })
          }
          onClose={() => setOpen(false)}
          onCancel={() => setOpen(false)}
          data-testid="input-required-modal"
          class="max-h-[80vh] w-full max-w-xl overflow-auto rounded-xl bg-surface-page p-4 text-primary backdrop:bg-black/60"
        >
          <button type="button" onClick={() => setOpen(false)} aria-label="Close input required">
            Close
          </button>
          <Show when={questions().length > 0} fallback={<p>No input required</p>}>
            <p>Agent has stopped and is waiting for your input</p>
            <For each={questions()}>
              {({ sessionId, title, question }) => (
                <section aria-label={title}>
                  <h2>{title}</h2>
                  <AgentQuestionCard
                    request={question.request}
                    kind={question.kind}
                    prompt={question.prompt}
                    options={question.options ?? []}
                    timestamp=""
                    onSubmit={answer =>
                      apiClient.answerQuestion(sessionId, question.request, answer)
                    }
                  />
                </section>
              )}
            </For>
          </Show>
        </dialog>
      </Show>
    </>
  );
}
