/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The promotion monitor's inbox items as the dashboard shows them: the
 * plugin's own `inboxItems` data as the cards the host broadcasts, rendered by
 * the dashboard's `PluginInboxList`.
 *
 * The host's `InboxModel` (js-libs/plugin-host/src/inbox.ts) is not imported:
 * its module pulls the host's Node-only protocol types into the WebUI type
 * check. {@link hostCards} applies the two things the model does to these
 * items: attribution to the plugin and urgency order. Its third, text
 * sanitization, leaves the plugin's titles unchanged, and
 * js-libs/plugin-host/tests/promotion-monitor-render.test.ts checks that the
 * real model yields exactly these cards.
 *
 * The card shows the title, urgency, source and actions; an item's `body` is
 * carried but not drawn by today's card, so the item's body text is listed
 * under the cards for the review.
 */

import { For, Show } from 'solid-js';
import { PluginInboxList, type InboxCard } from '~/components/plugins/LivePluginInbox';
import {
  INBOX_CONTRIBUTION,
  inboxItems,
  type PromotionInboxItem,
} from '../../../../../js-libs/plugin-host/plugins/promotion-monitor/inbox-items.mjs';
import type { PanelState } from './fixtures';

export interface PromotionInboxCardsProps {
  state: PanelState;
  /** Show only these item kinds (`promotion.<condition>`); all when absent. */
  kinds?: string[];
  /** The pr-red quiet time, in hours (the plugin option). */
  redQuietHours?: number;
}

/** The items a story shows: the plugin's, optionally narrowed to some kinds. */
export function storyItems(props: PromotionInboxCardsProps): PromotionInboxItem[] {
  const items = inboxItems(
    props.state,
    props.redQuietHours === undefined ? {} : { redQuietHours: props.redQuietHours },
  );
  return props.kinds ? items.filter(i => props.kinds!.includes(i.kind)) : items;
}

/** The host model's urgency rank (InboxModel: critical > high > normal > low). */
const URGENCY_RANK: Record<string, number> = { critical: 3, high: 2, normal: 1, low: 0 };

/**
 * The cards the host broadcasts for the plugin's items: attributed to the
 * plugin, in urgency order (stable, as the model orders equal timestamps).
 */
export function hostCards(items: PromotionInboxItem[]): InboxCard[] {
  const contributionId = `promotion-monitor:${INBOX_CONTRIBUTION}`;
  return items
    .map(item => ({
      key: `${contributionId}:${item.id}`,
      contributionId,
      itemId: item.id,
      source: 'promotion-monitor',
      isPlugin: true,
      kind: item.kind,
      title: item.title,
      body: item.body,
      urgency: item.urgency,
      actions: item.actions,
    }))
    .sort((a, b) => (URGENCY_RANK[b.urgency] ?? 1) - (URGENCY_RANK[a.urgency] ?? 1));
}

export function PromotionInboxCards(props: PromotionInboxCardsProps) {
  const items = () => storyItems(props);
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary">
      <div class="max-w-md rounded-lg border border-bdr bg-surface-card">
        {/* LivePluginInbox's section, minus its SSE subscription. */}
        <section class="flex flex-col gap-2 px-6 py-4" data-testid="plugin-inbox">
          <PluginInboxList cards={hostCards(items())} onAction={() => undefined} />
        </section>
      </div>
      <Show when={items().length > 0}>
        <details class="mt-4 max-w-md text-xs text-secondary">
          <summary class="cursor-pointer text-muted">Item bodies (not drawn by the card)</summary>
          <ul class="mt-2 flex flex-col gap-1">
            <For each={items()}>
              {i => (
                <li>
                  <span class="text-muted">{i.id}:</span> {i.body}
                </li>
              )}
            </For>
          </ul>
        </details>
      </Show>
    </div>
  );
}
