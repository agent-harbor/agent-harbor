/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LivePluginInbox — the dashboard Input-Required inbox surface for plugin
 * `inbox-item` contributions (Plugin-Framework X7b, OSS tier).
 *
 * The host owns everything here: a plugin only ever supplies typed item DATA
 * (title, urgency, the closed `actions[]` vocabulary), never markup. This
 * component subscribes to the host's `plugin.inbox.state` SSE stream (a
 * host-ORDERED card snapshot — urgency desc, agent-before-plugin, ts asc) and
 * renders each card from typed fields, source-attributed so plugin items are
 * visibly distinct from agent task cards. An action click round-trips to the host
 * as a `contribution/event`; the host applies the action's terminal semantics
 * (dismiss/approve → the item drops out) and re-broadcasts the snapshot.
 *
 * Trust boundary: plugin code never runs in the browser — the browser only ever
 * receives host-owned, typed card data. The whole surface only mounts behind
 * `experimental.plugins`; with the flag off nothing here loads, connects, or
 * renders.
 */

import { createSignal, onCleanup, onMount, For, Show } from 'solid-js';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
import { TENANT_HEADER, tenantEventSourceInit, withTenantParam } from './tenant';

const INBOX_STATE_EVENT = 'plugin.inbox.state';

export interface InboxCardAction {
  id: string;
  label: string;
  kind: 'open' | 'approve' | 'snooze' | 'dismiss';
  href?: string;
}

export interface InboxCard {
  key: string;
  contributionId: string;
  itemId: string;
  source: string;
  isPlugin: boolean;
  kind: string;
  title: string;
  body?: string;
  urgency: string;
  actions: InboxCardAction[];
}

export interface LivePluginInboxProps {
  /** SSE endpoint for host-ordered `plugin.inbox.state` card snapshots. */
  inboxUrl: string;
  /** Endpoint the runtime POSTs inbox action `contribution/event`s to. */
  eventsUrl: string;
  /** The authenticated viewer's tenant (the `tenantId` from `/api/v1/user/me`);
   * sent so the server binds this
   * stream to the viewer's tenant. Absent ⇒ default single-tenant path. */
  tenant?: string | undefined;
  /** Where the snapshots come from and the actions go; absent: the live SSE
   * stream and event endpoint above. A story or a test supplies a stand-in. */
  transport?: PluginInboxTransport;
}

/** The two directions of the inbox's link to the plugin host. */
export interface PluginInboxTransport {
  /** Starts delivering host-ordered card snapshots; returns the disconnect. */
  connect: (handlers: {
    onOpen: () => void;
    onSnapshot: (cards: InboxCard[]) => void;
  }) => () => void;
  /** Forwards an action click to the host. */
  act: (card: InboxCard, action: InboxCardAction) => void;
}

/** The live transport: the `plugin.inbox.state` SSE stream and the event endpoint. */
export function createLivePluginInboxTransport(props: {
  inboxUrl: string;
  eventsUrl: string;
  tenant?: string | undefined;
}): PluginInboxTransport {
  return {
    act: (card, action) => {
      const headers: Record<string, string> = { 'Content-Type': 'application/json' };
      if (props.tenant) headers[TENANT_HEADER] = props.tenant;
      void fetch(props.eventsUrl, {
        method: 'POST',
        headers,
        body: JSON.stringify({
          contributionId: card.contributionId,
          itemId: card.itemId,
          actionId: action.id,
          surface: 'web',
          type: 'action',
          name: action.id,
        }),
        // Include the same-origin session cookie only when a tenant is known so the
        // server can authorize it; otherwise never send credentials.
        credentials: props.tenant ? 'include' : 'omit',
      }).catch(() => {
        /* a transient event-post failure must never crash the WebUI */
      });
    },
    connect: handlers => {
      if (typeof window === 'undefined' || typeof EventSource === 'undefined') return () => {};
      const source = new EventSource(
        withTenantParam(props.inboxUrl, props.tenant),
        tenantEventSourceInit(props.tenant),
      );
      source.addEventListener('open', () => handlers.onOpen());
      source.addEventListener(INBOX_STATE_EVENT, (ev: MessageEvent) => {
        try {
          const payload = JSON.parse(ev.data) as { items: InboxCard[] };
          handlers.onSnapshot(Array.isArray(payload.items) ? payload.items : []);
        } catch {
          /* a malformed snapshot is dropped; the list keeps its last good state */
        }
      });
      return () => source.close();
    },
  };
}

const URGENCY_CLASS: Record<string, string> = {
  critical: 'chip-error',
  high: 'chip-waiting',
  normal: 'chip-brand',
  low: 'chip-neutral',
};

/** The urgency chip's words; an urgency this client does not know is shown as sent. */
const URGENCY_LABEL: Record<string, Msg> = {
  critical: t({ comment: "A plugin inbox item's urgency." })`critical`,
  high: t({ comment: "A plugin inbox item's urgency." })`high`,
  normal: t({ comment: "A plugin inbox item's urgency." })`normal`,
  low: t({ comment: "A plugin inbox item's urgency." })`low`,
};

/** The source badge: the plugin that raised the item, or the agent. */
function sourceBadge(card: InboxCard): string {
  if (!card.isPlugin) {
    return format(
      t({ ctx: 'source', comment: 'An inbox item raised by an agent, not a plugin.' })`agent`,
    );
  }
  const source = card.source;
  return format(
    t({ comment: 'An inbox item raised by a plugin; the placeholder is its id.' })`plugin · ${source}`,
  );
}

export interface PluginInboxListProps {
  /** The host-ordered cards to show; nothing renders while it is empty. */
  cards: InboxCard[];
  /** Called when an action button of a card is clicked. */
  onAction: (card: InboxCard, action: InboxCardAction) => void;
}

/**
 * The "Input Required" list of inbox cards, each rendered from its typed
 * fields. Exported so StoryBook prototypes of a plugin's inbox items show them
 * as the dashboard does.
 */
export function PluginInboxList(props: PluginInboxListProps) {
  return (
    <Show when={props.cards.length > 0}>
      <h2 class="text-[10px] font-bold uppercase tracking-wider text-muted">
        {format(t`Input Required`)}
      </h2>
      <div class="flex flex-col gap-2" data-testid="plugin-inbox-list">
        <For each={props.cards}>
          {card => (
            <article
              class="rounded-lg border border-bdr bg-surface-page px-3 py-2.5"
              data-testid="plugin-inbox-card"
              data-plugin-inbox-source={card.source}
              data-plugin-inbox-kind={card.kind}
              data-plugin-inbox-item={card.itemId}
              data-plugin-inbox-attributed={card.isPlugin ? 'plugin' : 'agent'}
            >
              <div class="mb-1 flex items-center gap-1.5">
                <span class={`chip ${URGENCY_CLASS[card.urgency] ?? URGENCY_CLASS['normal']}`}>
                  {URGENCY_LABEL[card.urgency]
                    ? format(URGENCY_LABEL[card.urgency]!)
                    : card.urgency}
                </span>
                <span class="chip chip-neutral" data-testid="plugin-inbox-source-badge">
                  {sourceBadge(card)}
                </span>
              </div>
              <p
                class="text-[11px] leading-relaxed text-primary"
                data-testid="plugin-inbox-title"
                dir="auto"
              >
                {card.title}
              </p>
              <Show when={card.actions.length > 0}>
                <div class="mt-2 flex flex-wrap gap-1.5">
                  <For each={card.actions}>
                    {action => (
                      <button
                        type="button"
                        class="rounded bg-surface-hover px-2 py-1 text-[9px] text-secondary hover:text-primary"
                        data-ah-inbox-action={action.id}
                        data-ah-inbox-action-kind={action.kind}
                        onClick={() => props.onAction(card, action)}
                        dir="auto"
                      >
                        {action.label}
                      </button>
                    )}
                  </For>
                </div>
              </Show>
            </article>
          )}
        </For>
      </div>
    </Show>
  );
}

export default function LivePluginInbox(props: LivePluginInboxProps) {
  const [cards, setCards] = createSignal<InboxCard[]>([]);
  const [connected, setConnected] = createSignal(false);
  const transport = props.transport ?? createLivePluginInboxTransport(props);
  let disconnect: (() => void) | undefined;

  const send = (card: InboxCard, action: InboxCardAction): void => {
    transport.act(card, action);
    // `open` additionally follows its link (host-declared navigation semantics).
    if (action.kind === 'open' && action.href && typeof window !== 'undefined') {
      window.open(action.href, '_blank', 'noopener');
    }
  };

  onMount(() => {
    disconnect = transport.connect({ onOpen: () => setConnected(true), onSnapshot: setCards });
  });

  onCleanup(() => {
    disconnect?.();
    disconnect = undefined;
  });

  return (
    <section
      class="flex flex-col gap-2 px-6 py-4"
      data-testid="plugin-inbox"
      data-plugin-inbox-connected={connected() ? 'true' : 'false'}
    >
      <PluginInboxList cards={cards()} onAction={send} />
    </section>
  );
}
