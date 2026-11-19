/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The third option of the task page's centre view switch, after Activity and
 * Terminal: the session's LLM traffic (specs/LLM-Traffic-Visualizer.md). It
 * behaves as the header's "LLM traffic" button did (`LlmTrafficButton`,
 * specs/LLM-Traffic-Sources.md LTS-AREQ2): it asks the session's availability
 * on load; when the server established that there is no traffic (`none`) it is
 * gray and says why on hover, focus and click; otherwise it is the link to
 * `/traffic/{id}`, also while the check runs and when it fails.
 *
 * Drawn as a segment of the view switch, with an arrow that says it opens a
 * page rather than a view in place.
 */

import { createResource, createSignal, Show, type JSX } from 'solid-js';

import type { LlmTrafficAvailability } from '@agent-harbor/rest-client';
import { trafficButtonState, type TrafficAvailabilityCheck } from '~/viewmodel/llm-traffic-vm';

export interface LlmTrafficTabProps {
  sessionId: string;
  loadAvailability: (sessionId: string) => Promise<LlmTrafficAvailability>;
  /** The look of the switch's other segments, unselected. */
  class: string;
}

function OpensPageIcon(): JSX.Element {
  return (
    <svg class="h-3 w-3 opacity-60" fill="none" stroke="currentColor" viewBox="0 0 24 24">
      <path
        stroke-linecap="round"
        stroke-linejoin="round"
        stroke-width="2"
        d="M7 17L17 7M9 7h8v8"
      />
    </svg>
  );
}

export function LlmTrafficTab(props: LlmTrafficTabProps): JSX.Element {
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
  const tooltipId = () => `llm-traffic-tab-why-${props.sessionId}`;

  return (
    <Show
      when={state().disabled}
      fallback={
        <a
          class={`${props.class} inline-flex items-center gap-1`}
          href={`/traffic/${encodeURIComponent(props.sessionId)}`}
          title="The session's LLM traffic (opens the traffic page)"
          data-testid="llm-traffic-link"
        >
          {/* "RAW LLM" (the operator, 2026-11-19: GUI | TUI | RAW LLM). */}
          RAW LLM
          <OpensPageIcon />
        </a>
      }
    >
      {/* A span, not a disabled <button>: a disabled button receives no
          click or focus, and the click is what shows the explanation. */}
      <span
        class="relative inline-flex cursor-not-allowed items-center gap-1 rounded px-2.5 py-1 text-xs font-medium text-muted/70"
        role="link"
        aria-disabled="true"
        tabIndex={0}
        title={state().tooltip}
        aria-describedby={tooltipId()}
        data-testid="llm-traffic-link"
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
        RAW LLM
        <span
          id={tooltipId()}
          role="tooltip"
          hidden={!tooltipOpen()}
          class="absolute left-0 top-full z-20 mt-1 w-72 whitespace-normal rounded border border-bdr bg-surface-card p-2 text-left text-xs font-normal text-primary opacity-100 shadow"
        >
          {state().tooltip}
        </span>
      </span>
    </Show>
  );
}
