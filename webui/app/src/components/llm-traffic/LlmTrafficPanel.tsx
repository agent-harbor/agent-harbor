/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM traffic view over its view model: `LlmTrafficView` once the list is
 * read, the load's error or a loading line before. The `/traffic/{id}` page
 * and the task page's RAW LLM view (TDP-AREQ24) both render it.
 */

import { Show, type JSX } from 'solid-js';

import { LlmTrafficView } from './LlmTrafficView';
import type { LlmTrafficPageVM } from '~/viewmodel/llm-traffic-page-vm';

export function LlmTrafficPanel(props: { vm: LlmTrafficPageVM }): JSX.Element {
  const vm = () => props.vm;
  return (
    <Show
      when={vm().data()}
      fallback={
        <div
          class="flex h-full items-center justify-center bg-surface-section text-sm text-muted"
          data-testid="llm-traffic-loading"
        >
          {vm().loadError() ?? 'Loading LLM traffic…'}
        </div>
      }
    >
      {current => (
        <LlmTrafficView
          sessionId={vm().sessionId()}
          data={current()}
          filter={vm().filter()}
          selectedId={vm().selectedId()}
          detail={vm().detail.error ? undefined : vm().detail()}
          detailError={vm().detail.error ? String(vm().detail.error) : undefined}
          live={vm().live()}
          harUrl={vm().harUrl()}
          jsonlUrl={vm().jsonlUrl()}
          onFilter={filter => vm().setFilter(filter)}
          onSelect={id => vm().select(id)}
          {...(vm().loadTerminal ? { loadTerminal: vm().loadTerminal! } : {})}
        />
      )}
    </Show>
  );
}
