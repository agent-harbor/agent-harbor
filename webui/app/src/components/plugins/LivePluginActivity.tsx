/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LivePluginActivity — the per-user activity feed surface for plugin
 * `activity-feed` contributions (Plugin-Framework X7b, COMMERCIAL tier).
 *
 * Commercial-tier plugins contribute informational per-user activity items; the
 * host owns ordering/virtualization and SANITIZES every item's text. This
 * component subscribes to the host's `plugin.activity.state` SSE stream (a
 * host-ordered, host-sanitized card snapshot) and renders each card from typed
 * fields.
 *
 * Tier gate: this component only mounts when `experimental.plugins` is on AND the
 * deployment is commercial (`commercialAnalytics`). On an OSS deployment it is
 * never rendered and the activity payload is never fetched — exactly as the WebUI
 * never fetches the `promptFeed`/`commercialAnalytics` payload when the capability
 * is off. Plugin code never runs in the browser.
 */

import { createSignal, onCleanup, onMount, For, Show } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { tenantEventSourceInit, withTenantParam } from './tenant';

const ACTIVITY_STATE_EVENT = 'plugin.activity.state';

interface ActivityCard {
  id: string;
  contributionId: string;
  kind: string;
  title: string;
  body?: string;
}

export interface LivePluginActivityProps {
  /** SSE endpoint for host-ordered `plugin.activity.state` card snapshots. */
  activityUrl: string;
  /** The authenticated viewer's tenant (the `tenantId` from `/api/v1/user/me`);
   * sent so the server binds this
   * stream to the viewer's tenant. Absent ⇒ default single-tenant path. */
  tenant?: string | undefined;
}

export default function LivePluginActivity(props: LivePluginActivityProps) {
  const [cards, setCards] = createSignal<ActivityCard[]>([]);
  const [connected, setConnected] = createSignal(false);
  let source: EventSource | undefined;

  onMount(() => {
    if (typeof window === 'undefined' || typeof EventSource === 'undefined') return;
    source = new EventSource(
      withTenantParam(props.activityUrl, props.tenant),
      tenantEventSourceInit(props.tenant),
    );
    source.addEventListener('open', () => setConnected(true));
    source.addEventListener(ACTIVITY_STATE_EVENT, (ev: MessageEvent) => {
      try {
        const payload = JSON.parse(ev.data) as { items: ActivityCard[] };
        setCards(Array.isArray(payload.items) ? payload.items : []);
      } catch {
        /* a malformed snapshot is dropped; the list keeps its last good state */
      }
    });
  });

  onCleanup(() => {
    source?.close();
    source = undefined;
  });

  return (
    <section
      class="flex flex-col gap-2"
      data-testid="plugin-activity"
      data-plugin-activity-connected={connected() ? 'true' : 'false'}
    >
      <Show when={cards().length > 0}>
        <h2 class="text-[10px] font-bold uppercase tracking-wider text-muted">
          {format(t`Activity`)}
        </h2>
        <div class="flex flex-col gap-2" data-testid="plugin-activity-list">
          <For each={cards()}>
            {card => (
              <article
                class="rounded-lg border border-bdr bg-surface-page px-3 py-2"
                data-testid="plugin-activity-card"
                data-plugin-activity-kind={card.kind}
                data-plugin-activity-id={card.id}
              >
                <p class="text-[11px] text-primary" data-testid="plugin-activity-title" dir="auto">
                  {card.title}
                </p>
                <Show when={card.body}>
                  <p class="mt-0.5 text-[10px] text-muted" dir="auto">
                    {card.body}
                  </p>
                </Show>
              </article>
            )}
          </For>
        </div>
      </Show>
    </section>
  );
}
