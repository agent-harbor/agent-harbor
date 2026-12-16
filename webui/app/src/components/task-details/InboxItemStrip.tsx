/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The strip under a task-details page's header (specs/Inbox-Prioritization.md
 * § "Navigation: Prev and Next beside the Bell", § "WebUI Changes"): the
 * session's warmth chip with the countdown and, while the session waits in the
 * inbox, the selector's explanation line and, when the operator arrived
 * through Prev / Next, its place ("2 of 5").
 *
 * The priority is not here: it is the light before the task name in the top
 * bar (TDP-AREQ5, `TaskPriorityLight`), which also owns the keys 1 to 4.
 */

import { Present } from '@agent-harbor/webui-shared/components/common/Present';
import { Show, createEffect } from 'solid-js';

import type { SessionCacheWarmth } from '@agent-harbor/rest-client';
import { WarmthChip } from '@agent-harbor/webui-shared/components/inbox/InboxChips';
import { StatusBarDivider } from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { liveExplanation } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useInbox } from '../../contexts/InboxContext';

export interface InboxItemStripProps {
  sessionId: string;
  /** The session's warmth estimate as the session record has it. */
  cacheWarmth: SessionCacheWarmth | undefined;
  /** Whether the page is on screen; a warm page leaves the inbox's "seen" mark alone (TDP-AREQ1). */
  active?: boolean;
  /**
   * `strip` (the default): its own row under a header. `inline`: the same
   * items as a group of the page status bar.
   */
  variant?: 'strip' | 'inline';
}

export function InboxItemStrip(props: InboxItemStripProps) {
  const inbox = useInbox();
  const item = () => inbox?.itemFor(props.sessionId) ?? null;
  createEffect(() => {
    // This is the session the page focuses: the item on screen.
    if (props.active === false) return;
    inbox?.show(props.sessionId);
  });
  const warmth = () => item()?.cacheWarmth ?? props.cacheWarmth;
  const serverNow = () => inbox?.serverNow() ?? Date.now();

  return (
    <div
      class={
        props.variant === 'inline'
          ? 'flex flex-none items-center gap-1.5 whitespace-nowrap text-xs'
          : 'flex flex-wrap items-center gap-2 border-b border-bdr-subtle bg-surface-page/60 px-4 py-1.5 text-xs'
      }
      data-testid="inbox-item-strip"
      data-session-id={props.sessionId}
    >
      <WarmthChip warmth={warmth()} serverNowMs={serverNow()} />
      <Present when={item()}>
        {current => (
          <>
            {/* In the status bar it is a labelled item of its own, after a
                divider, at the bar's 12 px: not loose text after the hints. */}
            <Show when={props.variant === 'inline'}>
              <StatusBarDivider />
              <span class="flex-none text-muted">{format(t`Inbox`)}</span>
            </Show>
            <span
              class="min-w-0 truncate text-secondary"
              classList={{ 'max-w-[22rem]': props.variant === 'inline' }}
              title={liveExplanation(current(), serverNow())}
              data-testid="inbox-explanation"
            >
              {liveExplanation(current(), serverNow())}
            </span>
          </>
        )}
      </Present>
      <Present when={inbox?.arrivedByNavigation() && inbox.position()}>
        {place => (
          <span class="font-mono text-muted" data-testid="inbox-position">
            {(() => {
              const index = place().index;
              const total = place().total;
              return format(
                t({
                  comment: "The item's place in the inbox navigation, e.g. 2 of 5",
                })`${index} of ${total}`,
              );
            })()}
          </span>
        )}
      </Present>
    </div>
  );
}
