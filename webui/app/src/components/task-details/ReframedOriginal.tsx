/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The original agent's question at the head of a Manager's reframed question
 * (TDP-AREQ26 "The form first"; FM-AREQ55): collapsed to its text and its
 * options, so both questions are on screen, with **Ask the agent's question
 * instead** as a secondary button (which ends the Manager's ownership and
 * lists the original again).
 */

import { For, Show, type JSX } from 'solid-js';

export interface ReframedOriginalProps {
  /** Who asked the original (the session or agent name). */
  asker: string;
  /** The original question's text. */
  question: string;
  /** Its options' labels, when it offered a choice. */
  options?: readonly { id: string; label: string }[] | undefined;
  /** Ask the agent's question instead; none: the button is not shown. */
  onAskInstead?: (() => void) | undefined;
}

export function ReframedOriginal(props: ReframedOriginalProps): JSX.Element {
  return (
    <div
      class="mx-2 mt-2 flex items-start gap-2 rounded bg-surface-section px-2 py-1.5 text-xs"
      data-testid="reframed-original"
    >
      <div class="min-w-0 flex-1">
        <p class="m-0 text-secondary">{props.asker} asked</p>
        <p class="m-0 line-clamp-2 text-[13px] leading-5 text-heading" title={props.question}>
          {props.question}
        </p>
        <Show when={props.options && props.options.length > 0}>
          <ul class="m-0 mt-1 flex flex-wrap gap-1 p-0" aria-label="Its options">
            <For each={props.options}>
              {option => (
                <li class="list-none rounded bg-surface-hover px-1.5 py-px text-secondary">
                  {option.label}
                </li>
              )}
            </For>
          </ul>
        </Show>
      </div>
      <Show when={props.onAskInstead}>
        <button
          type="button"
          class="btn btn-secondary btn-sm flex-none"
          data-testid="reframed-ask-original"
          onClick={() => props.onAskInstead?.()}
        >
          Ask the agent's question instead
        </button>
      </Show>
    </div>
  );
}
