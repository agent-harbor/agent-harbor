/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's "LLM traffic" button (`specs/LLM-Traffic-Sources.md`
 * LTS-AREQ2).
 *
 * It asks the session's availability on load. When the server established
 * that the session has no traffic (`none`), the button is drawn gray and
 * disabled. Its tooltip, shown on hover, on keyboard focus and on click,
 * says why. Otherwise it is the link to `/traffic/{id}`, also while the
 * check runs and when it fails, so a failed check never hides traffic.
 */

import { createResource, createSignal, Show, type JSX } from 'solid-js';

import type { LlmTrafficAvailability } from '@agent-harbor/rest-client';
import { trafficButtonState, type TrafficAvailabilityCheck } from '~/viewmodel/llm-traffic-vm';

export interface LlmTrafficButtonProps {
  sessionId: string;
  /** `apiClient.getLlmTrafficAvailability` on the page. */
  loadAvailability: (sessionId: string) => Promise<LlmTrafficAvailability>;
}

const LINK_CLASS =
  'hidden flex-shrink-0 rounded px-2 py-1 text-xs text-secondary hover:bg-surface-hover sm:inline';
const DISABLED_CLASS =
  'relative hidden flex-shrink-0 cursor-not-allowed rounded px-2 py-1 text-xs text-muted opacity-60 sm:inline';

export function LlmTrafficButton(props: LlmTrafficButtonProps): JSX.Element {
  const [report] = createResource(
    () => props.sessionId,
    id => props.loadAvailability(id),
  );
  const check = (): TrafficAvailabilityCheck => {
    if (report.error) return { status: 'failed' };
    const availability = report.state === 'ready' ? report() : undefined;
    return availability ? { status: 'ready', availability } : { status: 'loading' };
  };
  const state = () => trafficButtonState(check());
  const [tooltipOpen, setTooltipOpen] = createSignal(false);
  const tooltipId = () => `llm-traffic-why-${props.sessionId}`;

  return (
    <Show
      when={state().disabled}
      fallback={
        <a
          class={LINK_CLASS}
          href={`/traffic/${encodeURIComponent(props.sessionId)}`}
          data-testid="llm-traffic-link"
        >
          LLM traffic
        </a>
      }
    >
      {/* A span, not a disabled <button>: a disabled button receives no
          click or focus, and the click is what shows the explanation. */}
      <span
        class={DISABLED_CLASS}
        role="link"
        aria-disabled="true"
        tabIndex={0}
        title={state().tooltip}
        aria-describedby={tooltipId()}
        data-testid="llm-traffic-link"
        // Opens, never toggles: in a browser the mousedown focuses the
        // control (which opens it) before the click arrives.
        onClick={() => setTooltipOpen(true)}
        onFocus={() => setTooltipOpen(true)}
        onBlur={() => setTooltipOpen(false)}
        onKeyDown={event => {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            setTooltipOpen(open => !open);
          } else if (event.key === 'Escape') {
            setTooltipOpen(false);
          }
        }}
      >
        LLM traffic
        <span
          id={tooltipId()}
          role="tooltip"
          hidden={!tooltipOpen()}
          class="absolute right-0 top-full z-20 mt-1 w-72 whitespace-normal rounded border border-bdr bg-surface-card p-2 text-left text-xs text-primary shadow"
        >
          {state().tooltip}
        </span>
      </span>
    </Show>
  );
}
