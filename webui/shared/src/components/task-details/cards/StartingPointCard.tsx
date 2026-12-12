/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * StartingPointCard -- the STARTED event at the top of the activity timeline
 * (the operator, 2026-11-18: "The starting point is a timeline event"): where
 * the session started ("Started from <starting point> · build … · image …"),
 * a pending or failed build or image cleanup when there is one, and the
 * starting point's details (what the status bar's chips once carried in their
 * tooltips) behind the card's expand control, in the timeline's own card style
 * (`ActivityCard`), drawn as a feed row: no frame, its text on the feed's text
 * edge (the operator, 2026-11-24: "I think it may actually work better without
 * a border"; activity-feed.md FEED-37).
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import type { StartingPointEventVM } from '../../../viewmodel/task-details-starting-point-event-vm.js';
import { format, t } from '../../../l10n';
import { ActivityCard } from '../ActivityCard.js';
import { MESSAGE_SLOT, SlottedText } from '../../common/message-slot.js';

export interface StartingPointCardProps {
  event: StartingPointEventVM;
}

/** The session's start as the timeline shows times (HH:MM:SS); empty when unknown. */
function eventTime(at: string | undefined): string {
  if (!at) return '';
  const date = new Date(at);
  if (Number.isNaN(date.getTime())) return '';
  return date.toLocaleTimeString('en-US', {
    hour12: false,
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  });
}

const copyText = (text: string) => {
  if (typeof navigator !== 'undefined' && navigator.clipboard) {
    void navigator.clipboard.writeText(text).catch(() => undefined);
  }
};

export function StartingPointCard(props: StartingPointCardProps): JSX.Element {
  const [open, setOpen] = createSignal(false);
  // "Started from <name>", the name in its own <code> element.
  const headline = () => {
    // The view-model's headline message: one translation for both.
    const name = MESSAGE_SLOT;
    return format(t({ comment: 'name: the starting point name' })`Started from ${name}`);
  };
  const detailsText = () =>
    [props.event.headline, ...props.event.details.map(d => `${d.label}: ${d.value}`)].join('\n');
  return (
    <div data-testid="starting-point-event">
      <ActivityCard
        type="started"
        frameless
        title={props.event.name ?? format(t`Starting point`)}
        timestamp={eventTime(props.event.at)}
        onCopy={() => copyText(detailsText())}
        onExpand={setOpen}
        collapsedBodyClass=""
      >
        <p
          class="text-xs text-secondary"
          title={detailsText()}
          data-testid="starting-point-headline"
        >
          <SlottedText
            text={headline()}
            wrapText={text => <span class="text-primary">{text}</span>}
            slots={[
              () => (
                <code
                  class="font-mono text-[11px] text-brand"
                  dir={props.event.name !== undefined ? 'ltr' : undefined}
                  data-testid="starting-point-name"
                >
                  {props.event.name ?? format(t`a starting point`)}
                </code>
              ),
            ]}
          />
          <For each={props.event.parts}>
            {part => (
              <>
                <span class="mx-1 text-muted">·</span>
                <span class="font-mono text-[11px]">{part}</span>
              </>
            )}
          </For>
        </p>
        <For each={props.event.alerts}>
          {alert => (
            <p
              class={`mt-1 text-[11px] ${alert.tone === 'failed' ? 'text-status-error' : 'text-status-warning'}`}
              role="status"
              data-testid={`starting-point-alert-${alert.kind}`}
              data-tone={alert.tone}
            >
              {alert.label}
              <Show when={alert.message}>
                <span class="text-muted"> — {alert.message}</span>
              </Show>
            </p>
          )}
        </For>
        <Show when={open() && props.event.details.length > 0}>
          <dl
            class="mt-2 grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 text-[11px]"
            data-testid="starting-point-details"
          >
            <For each={props.event.details}>
              {detail => (
                <>
                  <dt class="text-muted">{detail.label}</dt>
                  <dd class="min-w-0 break-all font-mono text-secondary" dir="auto">
                    {detail.value}
                  </dd>
                </>
              )}
            </For>
          </dl>
        </Show>
      </ActivityCard>
    </div>
  );
}

export default StartingPointCard;
