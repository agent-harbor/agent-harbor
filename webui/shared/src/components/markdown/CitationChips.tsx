/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CitationChips -- compact source chips for a chat turn's structured
 * citations. Each chip shows the marker number, the destination domain and
 * the page title, and opens externally. No favicons are fetched: loading them
 * would contact every cited host as soon as the transcript is opened.
 */

import { For, Show, createMemo, type JSX } from 'solid-js';

import { normalizeCitations } from './citations.js';

export interface CitationChipsProps {
  /** The turn's raw `citations` value; validated and normalised here. */
  citations: unknown;
}

export function CitationChips(props: CitationChipsProps): JSX.Element {
  const citations = createMemo(() => normalizeCitations(props.citations));

  return (
    <Show when={citations().length > 0}>
      <ul class="mt-2 flex flex-wrap gap-1.5" aria-label="Sources" data-testid="citation-chips">
        <For each={citations()}>
          {citation => (
            <li class="min-w-0 max-w-full">
              <a
                href={citation.url}
                target="_blank"
                rel="noopener noreferrer nofollow"
                title={[citation.title, citation.url, citation.snippet && `“${citation.snippet}”`]
                  .filter(Boolean)
                  .join('\n')}
                class="flex max-w-xs items-center gap-1.5 rounded border border-bdr-subtle bg-surface-hover px-2 py-0.5 text-[11px] text-secondary transition-colors hover:border-brand/40 hover:text-brand"
                data-testid="citation-chip"
              >
                <Show when={citation.marker !== undefined}>
                  <span class="font-mono text-muted">{citation.marker}</span>
                </Show>
                <span class="shrink-0 font-semibold">{citation.domain}</span>
                <Show when={citation.title}>
                  <span class="truncate text-muted">{citation.title}</span>
                </Show>
              </a>
            </li>
          )}
        </For>
      </ul>
    </Show>
  );
}

export default CitationChips;
