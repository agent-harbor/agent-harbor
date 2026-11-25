/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-ins for the plugin host as the WebUI's plugin surfaces meet it
 * (WTA-AREQ10), here for the promotion monitor (PMON): the panel container's
 * transport pushes the plugin's own `renderWeb` frame and, on an event, the
 * frame of the plugin's own `reduceEvent` (the worker round-trip); the
 * inbox's transport pushes the cards the host would broadcast for the
 * plugin's own `inboxItems`.
 *
 * The host's `InboxModel` (js-libs/plugin-host/src/inbox.ts) is not imported:
 * its module pulls the host's Node-only protocol types into the WebUI type
 * check. {@link hostCards} applies the two things the model does to these
 * items: attribution to the plugin and urgency order (the model's third, text
 * sanitization, leaves the plugin's titles unchanged;
 * js-libs/plugin-host/tests/promotion-monitor-render.test.ts checks that the
 * real model yields exactly these cards).
 */

import type { InboxCard, PluginInboxTransport } from '../components/plugins/LivePluginInbox';
import type { PluginPanelTransport } from '../components/plugins/LivePluginPanels';
import {
  reduceEvent,
  type PanelState,
} from '../../../../js-libs/plugin-host/plugins/promotion-monitor/panel-state.mjs';
import { renderWeb } from '../../../../js-libs/plugin-host/plugins/promotion-monitor/render-web.mjs';
import {
  INBOX_CONTRIBUTION,
  inboxItems,
  type PromotionInboxItem,
} from '../../../../js-libs/plugin-host/plugins/promotion-monitor/inbox-items.mjs';

/** The contribution id the plugin host gives the promotion panel (`<plugin>:<panel>`). */
export const PROMOTIONS_CONTRIBUTION = 'promotion-monitor:promotions';

/**
 * The panel container's link to a promotion monitor holding `state`. `row`:
 * the frames carry `span: "row"`, as the host sends them for the monitor,
 * whose manifest declares it (PF-AREQ1); `cell`: no `span`.
 */
export function createPromotionPanelTransport(
  initial: PanelState,
  span: 'cell' | 'row' = 'cell',
): PluginPanelTransport {
  let state = initial;
  let deliver: ((html: string) => void) | undefined;
  return {
    connect: handlers => {
      deliver = html =>
        handlers.onFrame({
          contributionId: PROMOTIONS_CONTRIBUTION,
          html,
          morph: 'outer',
          ...(span === 'row' ? { span: 'row' as const } : {}),
        });
      handlers.onOpen();
      deliver(renderWeb(state));
      return () => (deliver = undefined);
    },
    send: event => {
      const next = reduceEvent(state, event);
      if (next) {
        state = next;
        deliver?.(renderWeb(state));
      }
    },
  };
}

/** The host model's urgency rank (InboxModel: critical > high > normal > low). */
const URGENCY_RANK: Record<string, number> = { critical: 3, high: 2, normal: 1, low: 0 };

/** The cards the host broadcasts for the plugin's items: attributed to the plugin, in urgency order. */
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

export interface PromotionInboxOptions {
  state: PanelState;
  /** Only these item kinds (`promotion.<condition>`); all when absent. */
  kinds?: string[];
  /** The pr-red quiet time, in hours (the plugin option). */
  redQuietHours?: number;
}

/** The plugin's items for `state`, optionally narrowed to some kinds. */
export function promotionInboxItems(options: PromotionInboxOptions): PromotionInboxItem[] {
  const items = inboxItems(
    options.state,
    options.redQuietHours === undefined ? {} : { redQuietHours: options.redQuietHours },
  );
  return options.kinds ? items.filter(i => options.kinds!.includes(i.kind)) : items;
}

/** The inbox's link to a host carrying the promotion monitor's items; an action drops its card. */
export function createPromotionInboxTransport(
  options: PromotionInboxOptions,
): PluginInboxTransport {
  let cards = hostCards(promotionInboxItems(options));
  let deliver: ((cards: InboxCard[]) => void) | undefined;
  return {
    connect: handlers => {
      deliver = handlers.onSnapshot;
      handlers.onOpen();
      deliver(cards);
      return () => (deliver = undefined);
    },
    act: card => {
      cards = cards.filter(c => c.key !== card.key);
      deliver?.(cards);
    },
  };
}
