/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A ring in large-screen mode (specs/WebUI-PRD.md WCALL-AREQ9): a banner
 * across the top of the safe area, in large-screen type. It never covers
 * the decision or the verdict buttons, which sit below it, and it never
 * moves the focus: the remote reaches it with Up (WCALL-AREQ10's spatial
 * movement). POP-27's toast stays as it is in every other mode.
 */

import { Show, type JSX } from 'solid-js';

export interface LargeRingBannerProps {
  kind: 'urgent' | 'call_request';
  title: string;
  whyNow?: string | undefined;
  answer: () => void;
  decline: () => void;
}

const button =
  'inline-flex min-h-[3.75vw] items-center justify-center rounded-lg px-[1.5vw] text-[1.667vw] font-semibold focus-ring';

export function LargeRingBanner(props: LargeRingBannerProps): JSX.Element {
  const urgent = () => props.kind === 'urgent';
  return (
    <section
      role="region"
      aria-label={`${urgent() ? 'Urgent call' : 'Call request'}: ${props.title}`}
      class="fixed inset-x-[5vw] top-[5vh] z-50 flex items-center gap-[1.5vw] rounded-xl border-2 border-default bg-surface-popup px-[2vw] py-[1.2vw] text-[1.667vw] text-primary shadow-lg"
      data-testid="large-ring-banner"
    >
      <div class="min-w-0 flex-1">
        <p class="font-semibold">
          <span aria-hidden="true">☎ </span>
          {urgent() ? 'Urgent call' : 'Call request'}: {props.title}
        </p>
        <Show when={urgent() && props.whyNow}>
          {whyNow => <p class="text-secondary">Why now: {whyNow()}</p>}
        </Show>
      </div>
      <button
        type="button"
        class={`${button} bg-status-success text-white`}
        onClick={() => props.answer()}
        data-testid="large-ring-answer"
      >
        {urgent() ? 'Answer' : 'Accept'}
      </button>
      <button
        type="button"
        class={`${button} border-2 border-default text-primary`}
        onClick={() => props.decline()}
        data-testid="large-ring-decline"
      >
        Decline
      </button>
    </section>
  );
}
