/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The open questions (feedback requests) at the very top of a centre column,
 * one row each with the opened question's form dropping down over the feed
 * (TDP-AREQ22; FB-1..FB-8). One definition for the task page (the focused
 * session's questions) and the home page (a Manager conversation's, FB-8), so
 * the two read the same (WHOME-AREQ7).
 */

import { Show, type JSX } from 'solid-js';
import type { FeedbackResponseItem } from '@agent-harbor/rest-client';

import { FeedbackResponse } from './FeedbackResponse';
import { QuestionStrip } from './QuestionStrip';

export interface OpenQuestionsProps {
  questions: readonly FeedbackResponseItem[];
  openId: string | null;
  /** The element the open form stops above (QuestionStrip `bottomEdge`). */
  bottomEdge?: () => Element | undefined;
  onOpen: (id: string | null) => void;
  asker: (item: FeedbackResponseItem) => string;
  /** An answer the server did not record: the question and why (FB-6). */
  error: { id: string; message: string } | null;
  retrying: string | null;
  /** Sends the answer again; true once recorded. */
  onRetry: (id: string) => Promise<boolean>;
  /** Sends an answer; true once the server recorded it. */
  onRespond: (id: string, response: unknown) => Promise<boolean>;
}

export function OpenQuestions(props: OpenQuestionsProps): JSX.Element {
  return (
    <Show when={props.questions.length > 0}>
      <QuestionStrip
        questions={props.questions}
        openId={props.openId}
        {...(props.bottomEdge ? { bottomEdge: props.bottomEdge } : {})}
        onOpen={props.onOpen}
        asker={props.asker}
        error={props.error}
        retrying={props.retrying}
        onRetry={async id => {
          if (await props.onRetry(id)) props.onOpen(null);
        }}
        form={item => (
          <>
            <Show when={props.error?.id === item().id}>
              <p
                class="m-0 border-b border-l-[3px] border-b-bdr-subtle border-l-status-error px-4 py-2 text-xs text-status-error-text"
                role="alert"
                data-testid="feedback-request-error"
              >
                The answer was not sent: {props.error?.message}
              </p>
            </Show>
            <Show when={item().id} keyed>
              <FeedbackResponse
                feedbackId={item().id}
                taskId={item().taskId}
                feedbackType={item().type}
                question={item().question}
                asker={props.asker(item())}
                {...(item().options != null ? { options: item().options! } : {})}
                {...(item().attachments != null ? { attachments: item().attachments! } : {})}
                {...(item().context != null ? { context: item().context } : {})}
                {...(item().expiresAt != null ? { expiresAt: item().expiresAt! } : {})}
                {...(item().links?.content != null ? { contentUrl: item().links!.content! } : {})}
                onRespond={async (feedbackId, response) => {
                  if (await props.onRespond(feedbackId, response)) props.onOpen(null);
                }}
                onCancel={() => props.onOpen(null)}
              />
            </Show>
          </>
        )}
      />
    </Show>
  );
}
