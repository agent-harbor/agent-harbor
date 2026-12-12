/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CitationChips -- compact source chips for a chat turn's structured
 * citations. Each chip shows the marker number, the destination domain and
 * the page title, and opens externally. No favicons are fetched: loading them
 * would contact every cited host as soon as the transcript is opened.
 *
 * The same row carries a turn's links into the app (`links`: the fork that
 * served a Manager turn), drawn as the same chips and opened in place.
 */

import { For, Show, createMemo, type JSX } from 'solid-js';

import { normalizeCitations, sourcesLabel } from './citations.js';

/** A link into the app a turn carries (the fork that served it). */
export interface AppLink {
  /** An app path (`/tasks/<id>`); anything else is not drawn. */
  href: string;
  /** The chip's text (mono: an id). */
  label: string;
  /** The chip's tooltip. */
  title?: string;
}

/** An app-relative path: one leading `/`, not `//` or `/\` (another host). */
const isAppPath = (href: unknown): href is string =>
  typeof href === 'string' && /^\/(?![/\\])\S*$/.test(href);

export interface CitationChipsProps {
  /** The turn's raw `citations` value; validated and normalised here. */
  citations: unknown;
  /** Links into the app, after the citations. */
  links?: readonly AppLink[] | undefined;
}

const CHIP =
  'flex max-w-xs items-center gap-1.5 rounded border border-bdr-subtle bg-surface-hover px-2 py-0.5 text-[11px] text-secondary transition-colors hover:border-brand/40 hover:text-brand';

export function CitationChips(props: CitationChipsProps): JSX.Element {
  const citations = createMemo(() => normalizeCitations(props.citations));
  const links = createMemo(() => (props.links ?? []).filter(link => isAppPath(link.href)));

  return (
    <Show when={citations().length > 0 || links().length > 0}>
      <ul
        class="mt-2 flex flex-wrap gap-1.5"
        aria-label={sourcesLabel()}
        data-testid="citation-chips"
      >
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
                class={CHIP}
                data-testid="citation-chip"
              >
                <Show when={citation.marker !== undefined}>
                  <span class="font-mono text-muted" dir="ltr">
                    {citation.marker}
                  </span>
                </Show>
                <span class="shrink-0 font-semibold" dir="ltr">
                  {citation.domain}
                </span>
                <Show when={citation.title}>
                  <span class="truncate text-muted" dir="auto">
                    {citation.title}
                  </span>
                </Show>
              </a>
            </li>
          )}
        </For>
        <For each={links()}>
          {link => (
            <li class="min-w-0 max-w-full">
              <a href={link.href} title={link.title} class={CHIP} data-testid="app-link-chip">
                <span class="truncate font-mono" dir="ltr">
                  {link.label}
                </span>
              </a>
            </li>
          )}
        </For>
      </ul>
    </Show>
  );
}

export default CitationChips;
