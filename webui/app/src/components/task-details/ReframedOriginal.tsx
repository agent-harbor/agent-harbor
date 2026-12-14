/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The original agent's question at the head of a Manager's reframed question
 * (TDP-AREQ26 "The form first"; FM-AREQ55): collapsed to its text and its
 * options, so both questions are on screen, with **Ask the agent's question
 * instead** as a secondary button (which ends the Manager's ownership and
 * lists the original again; not available until the server has a route for
 * it).
 */

import { For, Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

export interface ReframedOriginalProps {
  /** Who asked the original (the session or agent name). */
  asker: string;
  /** The original question's text. */
  question: string;
  /** Its options' labels, when it offered a choice. */
  options?: readonly { id: string; label: string }[] | undefined;
}

export function ReframedOriginal(props: ReframedOriginalProps): JSX.Element {
  const askedBy = () => {
    const asker = props.asker;
    return format(
      t({
        comment: 'Heading over the original question; asker is a session or agent name',
      })`${asker} asked`,
    );
  };
  return (
    <div
      class="mx-2 mt-2 flex items-start gap-2 rounded bg-surface-section px-2 py-1.5 text-xs"
      data-testid="reframed-original"
    >
      <div class="min-w-0 flex-1">
        <p class="m-0 text-secondary">{askedBy()}</p>
        <p
          class="m-0 line-clamp-2 text-[13px] leading-5 text-heading"
          title={props.question}
          dir="auto"
        >
          {props.question}
        </p>
        <Show when={props.options && props.options.length > 0}>
          <ul class="m-0 mt-1 flex flex-wrap gap-1 p-0" aria-label={format(t`Its options`)}>
            <For each={props.options}>
              {option => (
                <li class="chip chip-neutral list-none" dir="auto">
                  {option.label}
                </li>
              )}
            </For>
          </ul>
        </Show>
      </div>
      {/* Ending the Manager's ownership needs a server route that does not
          exist yet (FM-AREQ55), so the action is shown, unavailable, and says
          so. */}
      <div class="flex flex-none flex-col items-end gap-0.5">
        <button
          type="button"
          class="btn btn-secondary btn-sm"
          disabled
          aria-describedby="reframed-ask-original-why"
          data-testid="reframed-ask-original"
        >
          {format(t`Ask the agent's question instead`)}
        </button>
        <span id="reframed-ask-original-why" class="text-[11px] text-secondary">
          {format(t`Not available yet`)}
        </span>
      </div>
    </div>
  );
}
