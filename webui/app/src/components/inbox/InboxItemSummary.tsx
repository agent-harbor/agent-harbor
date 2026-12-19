/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One waiting item as the inbox lists it: its place in the order, the
 * session's label, or what an item no session raised stands for (and the
 * server it is on, in a merged inbox), why it waits
 * with its countdown brought to the server's now, and the question, clamped.
 * The bell's list (InboxNavigation) and the inbox page's cards
 * (WINBOX-AREQ1) both draw it, so the two read alike.
 */

import { Show, type JSX } from 'solid-js';
import type { InboxItem } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import {
  inboxItemExplanation,
  inboxItemTitle,
  inboxItemTooltip,
} from '@agent-harbor/webui-shared/viewmodel/inbox-vm';

export interface InboxItemSummaryProps {
  item: InboxItem;
  /** The server's now (ms), for the explanation's countdown. */
  serverNowMs: number;
  /**
   * The label, drawn by the caller (the page's card makes it a link); the
   * plain label otherwise.
   */
  label?: JSX.Element;
}

export function InboxItemSummary(props: InboxItemSummaryProps): JSX.Element {
  return (
    <>
      <span class="flex w-full min-w-0 items-baseline gap-2">
        <span class="w-5 shrink-0 text-end tabular-nums text-secondary">
          {props.item.position}.
        </span>
        <span
          class="min-w-0 truncate"
          title={inboxItemTooltip(props.item)}
          dir="auto"
          data-testid="inbox-list-item-label"
        >
          {props.label ?? inboxItemTitle(props.item)}
        </span>
        <Show when={props.item.server}>
          {serverName => (
            <span
              class="shrink-0 font-mono text-xs text-muted"
              data-testid="inbox-list-item-server"
            >
              {(() => {
                const server = serverName();
                return format(
                  t({
                    comment: 'server is the name of a connected Agent Harbor server',
                  })`on ${server}`,
                );
              })()}
            </span>
          )}
        </Show>
      </span>
      <span class="self-stretch ps-7 pe-1 text-xs text-secondary">
        {inboxItemExplanation(props.item, props.serverNowMs)}
      </span>
      <Show when={props.item.question}>
        {question => (
          <span
            class="line-clamp-2 self-stretch ps-7 pe-1 text-xs text-muted [overflow-wrap:anywhere]"
            dir="auto"
          >
            {question()}
          </span>
        )}
      </Show>
    </>
  );
}
