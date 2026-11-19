/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The third option of the task page's centre view switch, after GUI and TUI:
 * RAW LLM, the session's LLM traffic in the centre column (TDP-AREQ24,
 * specs/LLM-Traffic-Visualizer.md). It asks the session's availability on
 * load (specs/LLM-Traffic-Sources.md LTS-AREQ2): when the server established
 * that there is no traffic (`none`) it is gray and says why on hover, focus
 * and click; otherwise it is a tab of the switch, also while the check runs
 * and when it fails.
 */

import { createResource, createSignal, Show, type JSX } from 'solid-js';

import type { LlmTrafficAvailability } from '@agent-harbor/rest-client';
import { trafficButtonState, type TrafficAvailabilityCheck } from '~/viewmodel/llm-traffic-vm';

export interface LlmTrafficTabProps {
  sessionId: string;
  loadAvailability: (sessionId: string) => Promise<LlmTrafficAvailability>;
  /** Whether RAW LLM is the view shown. */
  selected: boolean;
  /** Shows RAW LLM in the centre column. */
  onSelect: () => void;
  /** The look of the switch's other segments, as selected or not. */
  class: string;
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
        <button
          type="button"
          role="tab"
          aria-selected={props.selected}
          class={props.class}
          title="RAW LLM: the session's LLM requests and responses"
          data-testid="center-view-tab-raw-llm"
          onClick={() => props.onSelect()}
        >
          {/* "RAW LLM" (the operator, 2026-11-19: GUI | TUI | RAW LLM). */}
          RAW LLM
        </button>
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
        data-testid="center-view-tab-raw-llm"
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
