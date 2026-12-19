/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The third option of the task page's centre view switch, after GUI and TUI:
 * LLM, the session's LLM traffic in the centre column (TDP-AREQ24,
 * specs/LLM-Traffic-Visualizer.md). It asks the session's availability on
 * load (specs/LLM-Traffic-Sources.md LTS-AREQ2): when the server established
 * that there is no traffic (`none`) it is gray and says why on hover, focus
 * and click; otherwise it is a tab of the switch, also while the check runs
 * and when it fails.
 */

import { createResource, createSignal, Show, type JSX } from 'solid-js';

import type { LlmTrafficAvailability } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { trafficButtonState, type TrafficAvailabilityCheck } from '~/viewmodel/llm-traffic-vm';

/** The tab's name: the session's LLM traffic. */
const llmTabName = t({
  comment:
    "The view switch's tab of the session's LLM traffic (after GUI and TUI); an abbreviation usually kept as is",
})`LLM`;

export interface LlmTrafficTabProps {
  sessionId: string;
  loadAvailability: (sessionId: string) => Promise<LlmTrafficAvailability>;
  /** Whether LLM is the view shown. */
  selected: boolean;
  /** Shows LLM in the centre column. */
  onSelect: () => void;
  /** The look of the switch's other segments, as selected or not. */
  class: string;
  /** Its test id (default `center-view-tab-raw-llm`, the centre column's). */
  testId?: string;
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
  const testId = () => props.testId ?? 'center-view-tab-raw-llm';
  // Unique per switch: the column and a question's view may check one session.
  const tooltipId = () => `llm-traffic-tab-why-${props.sessionId}-${testId()}`;

  return (
    <Show
      when={state().disabled}
      fallback={
        <button
          type="button"
          role="tab"
          aria-selected={props.selected}
          class={props.class}
          title={format(t`The session's LLM requests and responses`)}
          data-testid={testId()}
          onClick={() => props.onSelect()}
        >
          {/* "LLM" (the operator, 2026-11-23: "Let's shorter RAW LLM to just LLM"; was GUI | TUI | RAW LLM). */}
          {format(llmTabName)}
        </button>
      }
    >
      {/* A span, not a disabled <button>: a disabled button receives no
          click or focus, and the click is what shows the explanation. */}
      <span
        class="segmented-item relative"
        role="link"
        aria-disabled="true"
        tabIndex={0}
        title={state().tooltip}
        aria-describedby={tooltipId()}
        data-testid={testId()}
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
        {format(llmTabName)}
        <span
          id={tooltipId()}
          role="tooltip"
          hidden={!tooltipOpen()}
          class="popup-surface absolute start-0 top-full z-50 mt-1 w-72 whitespace-normal px-2 py-1.5 text-start text-xs font-normal leading-[1.4] text-primary"
        >
          {state().tooltip}
        </span>
      </span>
    </Show>
  );
}
