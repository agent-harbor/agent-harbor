/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The pending-feedback banner of the Agent Harbor sidebar: the request the
 * reply box answers.
 *
 * The banner is rendered from the shared `ReplyInputVM` banner
 * (webui-shared). When the request shows a mockup derived from the user's own
 * product, the banner carries that mockup's disclaimer and renders it with
 * the question, in both halves -- a mockup, not the product; differences are
 * mockup artifacts, not proposed changes -- so the editor never presents
 * such a request without it (specs/Agent-Feedback.md § "Derived mockups").
 * A request whose mockup lost its disclaimer arrives as a refusal and is
 * shown as one, in place of the question.
 */

import type { ReplyInputBanner } from '@agent-harbor/webui-shared/viewmodel/reply-input-vm';
import { Show } from 'solid-js';

export function FeedbackBanner(props: { banner: ReplyInputBanner }) {
  return (
    <div class="ah-feedback-banner" data-testid="feedback-banner">
      <div>
        <p>{props.banner.title}</p>
        <Show
          when={props.banner.refusal === undefined}
          fallback={
            <strong role="alert" data-testid="feedback-refusal">
              This request cannot be shown: {props.banner.refusal}
            </strong>
          }
        >
          <strong data-testid="feedback-question">{props.banner.question}</strong>
        </Show>
        <Show when={props.banner.mockupDisclaimer}>
          {disclaimer => (
            <div
              class="ah-mockup-disclaimer"
              role="note"
              aria-label="Mockup disclaimer"
              data-testid="mockup-disclaimer"
            >
              <b>{disclaimer().mockup}</b> {disclaimer().differences}
            </div>
          )}
        </Show>
      </div>
      <span data-testid="feedback-id">{props.banner.feedbackId}</span>
    </div>
  );
}
