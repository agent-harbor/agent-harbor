/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A ring in large-screen mode (specs/WebUI-PRD.md WCALL-AREQ9): a banner at
 * the top of the call's column (`LargeScreenCall`'s `ring`), in large-screen
 * type. It is in the page's flow, so it pushes the call down and covers none
 * of it, and it never moves the focus: the remote reaches it with Up
 * (WCALL-AREQ10's spatial movement). POP-27's toast stays as it is in every
 * other mode.
 *
 * Text only in `--text-primary` on `--surface-page` (7:1 in every theme). The
 * banner's edge is `--border-interactive` and Answer's is `--status-success`,
 * each at least 3:1 on the page, and Answer carries an icon as well: no white
 * on a coloured fill, which is under 2:1 in the dark themes.
 */

import { Show, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

export interface LargeRingBannerProps {
  kind: 'urgent' | 'call_request';
  title: string;
  whyNow?: string | undefined;
  answer: () => void;
  decline: () => void;
}

/** A ring's headline, its kind and its title: the banner's, and the ring toast's announcement. */
export function ringHeadline(urgent: boolean, title: string): string {
  return urgent
    ? format(t({ comment: 'title is the call title the agent wrote' })`Urgent call: ${title}`)
    : format(t({ comment: 'title is the call title the agent wrote' })`Call request: ${title}`);
}

function whyNowText(reason: string): string {
  return format(
    t({ comment: 'reason is the agent-written reason the call is urgent' })`Why now: ${reason}`,
  );
}

const button =
  'inline-flex min-h-[3.75vw] items-center justify-center gap-[0.5vw] rounded-lg bg-surface-page px-[1.5vw] text-[1.667vw] font-semibold text-primary focus-ring focus-visible:ring-offset-4 focus-visible:ring-offset-surface-page';

export function LargeRingBanner(props: LargeRingBannerProps): JSX.Element {
  const urgent = () => props.kind === 'urgent';
  return (
    <section
      role="region"
      aria-label={ringHeadline(urgent(), props.title)}
      class="flex w-full flex-col gap-[1vw] rounded-xl border-[0.2vw] border-border-interactive bg-surface-page px-[2vw] py-[1.2vw] text-[1.667vw] text-primary"
      data-testid="large-ring-banner"
    >
      <div class="min-w-0">
        <p class="font-semibold" dir="auto">
          <span aria-hidden="true">☎ </span>
          {ringHeadline(urgent(), props.title)}
        </p>
        <Show when={urgent() && props.whyNow}>
          {whyNow => <p dir="auto">{whyNowText(whyNow())}</p>}
        </Show>
      </div>
      <div class="flex gap-[1vw]">
        <button
          type="button"
          class={`${button} border-[0.3vw] border-status-success`}
          onClick={() => props.answer()}
          data-testid="large-ring-answer"
        >
          <span aria-hidden="true">☎</span>
          {urgent() ? format(t({ ctx: 'call' })`Answer`) : format(t({ ctx: 'call' })`Accept`)}
        </button>
        <button
          type="button"
          class={`${button} border-[0.2vw] border-border-interactive`}
          onClick={() => props.decline()}
          data-testid="large-ring-decline"
        >
          {format(t({ ctx: 'call' })`Decline`)}
        </button>
      </div>
    </section>
  );
}
