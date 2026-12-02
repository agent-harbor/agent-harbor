/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A feedback option's description with its links (specs/Agent-Feedback.md
 * § "Related options"): a workspace path opens in the files sidebar, a URL in
 * a new tab, and everything else is plain text. Which spans are links is
 * decided by `lib/description-links` over the terminal's resolver; this view
 * only draws the segments, showing the plain text until they arrive.
 */

import { For, Match, Switch, createEffect, createSignal, on, onCleanup, type JSX } from 'solid-js';
import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';

import type { DescriptionSegment } from '../../lib/description-links';

export interface LinkedDescriptionProps {
  text: string;
  /** Cuts the text into segments; absent: the text stays plain. */
  linkify?: ((text: string) => Promise<DescriptionSegment[]>) | undefined;
  /** Opens a file in the files sidebar. */
  onOpenFile?: ((target: LinkTarget) => void) | undefined;
}

export function LinkedDescription(props: LinkedDescriptionProps): JSX.Element {
  const [segments, setSegments] = createSignal<DescriptionSegment[]>([
    { kind: 'text', text: props.text },
  ]);
  createEffect(
    on(
      () => [props.text, props.linkify] as const,
      ([text, linkify]) => {
        setSegments([{ kind: 'text', text }]);
        if (!linkify) return;
        // A newer text (or the form closing) discards this answer.
        let current = true;
        onCleanup(() => {
          current = false;
        });
        void linkify(text).then(next => {
          if (current) setSegments(next);
        });
      },
    ),
  );
  return (
    <For each={segments()}>
      {segment => (
        <Switch fallback={<>{segment.text}</>}>
          <Match when={segment.kind === 'file' && props.onOpenFile ? segment : undefined}>
            {file => (
              <button
                type="button"
                class="cursor-pointer border-0 bg-transparent p-0 font-[inherit] text-brand underline hover:no-underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand"
                title={(file() as Extract<DescriptionSegment, { kind: 'file' }>).title}
                data-testid="description-file-link"
                onClick={() =>
                  props.onOpenFile?.(
                    (file() as Extract<DescriptionSegment, { kind: 'file' }>).target,
                  )
                }
              >
                {file().text}
              </button>
            )}
          </Match>
          <Match when={segment.kind === 'url' ? segment : undefined}>
            {url => (
              <a
                href={(url() as Extract<DescriptionSegment, { kind: 'url' }>).url}
                target="_blank"
                rel="noopener noreferrer"
                title={(url() as Extract<DescriptionSegment, { kind: 'url' }>).title}
                class="break-all text-brand underline hover:no-underline"
                data-testid="description-url-link"
              >
                {url().text}
              </a>
            )}
          </Match>
        </Switch>
      )}
    </For>
  );
}
