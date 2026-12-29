/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An inbox item's originating session and its tags as clickable pills
 * (specs/Design-System/WebUI/inbox-page.md INBP-17; WINBOX-REQ4, AFB-REQ8).
 * Each pill is a `<button type="button">`, a Tab stop activated by Enter or
 * Space, that sets the inbox search to `session:<session id>` or
 * `tag:<tag>` through `onSearch`. A click never reaches the element around it
 * (a card's own click handler, a form). The pill whose term is the active
 * search is drawn selected.
 */

import { For, Show, type JSX } from 'solid-js';
import type { InboxItem } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { inboxItemTitle } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import {
  parseInboxSearch,
  sessionSearchQuery,
  tagSearchQuery,
} from '@agent-harbor/webui-shared/viewmodel/inbox-search';

/** Session labels longer than this are cut, the full label in the pill's `title`. */
const SESSION_MAX = 32;
/** Tags longer than this are cut, the full tag in the pill's `title`. */
const TAG_MAX = 24;

const cut = (text: string, max: number) =>
  [...text].length > max ? `${[...text].slice(0, max - 1).join('')}…` : text;

/** The originating session's label: the session's, else its task's title; none without either. */
export function originLabel(item: InboxItem): string | null {
  if (item.session) return inboxItemTitle(item);
  return item.taskTitle ?? item.taskId ?? null;
}

/** Whether `query` is exactly the one term `term` (the pill that set it is drawn selected). */
function isActive(query: string, term: string): boolean {
  const active = parseInboxSearch(query);
  const own = parseInboxSearch(term);
  return (
    active.length === 1 &&
    own.length === 1 &&
    active[0]!.kind === own[0]!.kind &&
    active[0]!.value === own[0]!.value
  );
}

const pillBase =
  'inline-flex h-5 max-w-full items-center gap-1 rounded-full border px-2 text-[11px] leading-none transition-colors hover:text-brand focus-ring';

export interface InboxIndicatorsProps {
  item: InboxItem;
  /** The active search (`''` for none), to draw the pill that set it selected. */
  search: string;
  /** Sets the search to the pill's term. */
  onSearch: (query: string) => void;
  class?: string;
}

export function InboxIndicators(props: InboxIndicatorsProps): JSX.Element {
  const sessionQuery = () => sessionSearchQuery(props.item);
  const label = () => originLabel(props.item);
  const activate = (event: MouseEvent, query: string) => {
    // The pill's own act only: no card focus, no form submit.
    event.preventDefault();
    event.stopPropagation();
    props.onSearch(query);
  };
  return (
    <Show when={label() !== null || (props.item.tags?.length ?? 0) > 0}>
      <span
        class={`flex min-w-0 flex-wrap items-center gap-1 ${props.class ?? ''}`}
        data-testid="inbox-indicators"
      >
        <Show when={sessionQuery() !== null && label()}>
          {name => (
            <button
              type="button"
              class={`${pillBase} ${
                isActive(props.search, sessionQuery()!)
                  ? 'border-brand-primary text-heading'
                  : 'border-bdr-subtle text-secondary'
              }`}
              title={name()}
              aria-label={(() => {
                const session = name();
                return format(
                  t({
                    comment: 'session is the label of the session that raised the inbox item',
                  })`Show inbox items from ${session}`,
                );
              })()}
              aria-pressed={isActive(props.search, sessionQuery()!)}
              data-testid="inbox-session-pill"
              onClick={event => activate(event, sessionQuery()!)}
            >
              <span aria-hidden="true">◧</span>
              <span class="truncate" dir="auto">
                {cut(name(), SESSION_MAX)}
              </span>
            </button>
          )}
        </Show>
        <For each={props.item.tags ?? []}>
          {tag => (
            <button
              type="button"
              class={`${pillBase} bg-surface-sunken font-mono ${
                isActive(props.search, tagSearchQuery(tag))
                  ? 'border-brand-primary text-heading'
                  : 'border-transparent text-secondary'
              }`}
              title={tag}
              aria-label={format(
                t({
                  comment: 'tag is a free-form label an agent put on its question',
                })`Show inbox items tagged ${tag}`,
              )}
              aria-pressed={isActive(props.search, tagSearchQuery(tag))}
              data-testid="inbox-tag-pill"
              data-tag={tag}
              onClick={event => activate(event, tagSearchQuery(tag))}
            >
              <span class="truncate" dir="auto">
                #{cut(tag, TAG_MAX)}
              </span>
            </button>
          )}
        </For>
      </span>
    </Show>
  );
}
