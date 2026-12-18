/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-ins for the plugin host as the WebUI's plugin surfaces meet it, for
 * the cloud-fit monitor's stories: the panel container's transport pushes
 * the plugin's own `renderWeb` frame and, on an event, the frame of the
 * plugin's own `reduceEvent` (the worker round-trip); the inbox's transport
 * pushes the cards the host would broadcast for the plugin's own
 * `inboxItems`, attributed to the plugin and in urgency order (what the
 * host's InboxModel does to them; see `stand-ins/plugins.ts`).
 */

import type { InboxCard, PluginInboxTransport } from '~/components/plugins/LivePluginInbox';
import type { PluginPanelTransport } from '~/components/plugins/LivePluginPanels';
import {
  reduceEvent,
  type PanelState,
} from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/panel-state.mjs';
import { renderWeb } from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/render-web.mjs';
import {
  INBOX_CONTRIBUTION_ID,
  inboxItems,
  type CloudFitInboxItem,
} from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/inbox-items.mjs';

/** The contribution id the plugin host gives the panel (`<plugin>:<panel>`). */
export const CLOUD_FIT_CONTRIBUTION = 'cloud-fit-monitor:cloud-fit';

/** The panel container's link to a monitor holding `state`; `row`: frames carry `span: "row"`. */
export function createCloudFitPanelTransport(
  initial: PanelState,
  span: 'cell' | 'row' = 'row',
): PluginPanelTransport {
  let state = initial;
  let deliver: ((html: string) => void) | undefined;
  return {
    connect: handlers => {
      deliver = html =>
        handlers.onFrame({
          contributionId: CLOUD_FIT_CONTRIBUTION,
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

const URGENCY_RANK: Record<string, number> = { critical: 3, high: 2, normal: 1, low: 0 };

/** The cards the host broadcasts for the plugin's items: attributed, in urgency order. */
export function cloudFitCards(items: CloudFitInboxItem[]): InboxCard[] {
  return items
    .map(item => ({
      key: `${INBOX_CONTRIBUTION_ID}:${item.id}`,
      contributionId: INBOX_CONTRIBUTION_ID,
      itemId: item.id,
      source: 'cloud-fit-monitor',
      isPlugin: true,
      kind: item.kind,
      title: item.title,
      body: item.body,
      urgency: item.urgency,
      actions: item.actions,
    }))
    .sort((a, b) => (URGENCY_RANK[b.urgency] ?? 1) - (URGENCY_RANK[a.urgency] ?? 1));
}

/** The inbox's link to a host carrying the monitor's items; an action drops its card. */
export function createCloudFitInboxTransport(state: PanelState): PluginInboxTransport {
  let cards = cloudFitCards(inboxItems(state));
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
