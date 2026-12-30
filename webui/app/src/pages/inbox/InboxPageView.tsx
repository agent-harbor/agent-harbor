/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox page, `/inbox` (specs/WebUI-PRD.md, WINBOX-REQ1), reached from
 * the bell's list ("Show all"): every waiting item as a card in the browse
 * page's card list (the workspace index's), in the server's order, in the
 * task page's shell. Focusing a card (a click, j / k, the arrows) or a click
 * on the session's name in it shows the item in the right sidebar: why it
 * waits, its question, a budget pause's top-ups, Open session, and the
 * session's changes (the changes sidebar in its branch scope, as on the
 * task page). A quiet control at the top of the list applies the new items
 * and the new order a refresh held back, so no card moves under the reader.
 * Renders from its ViewModel only.
 */

import {
  Match,
  Show,
  Switch,
  createEffect,
  createMemo,
  createSignal,
  on,
  onCleanup,
  untrack,
  type JSX,
} from 'solid-js';
import { PriorityChip, WarmthChip } from '@agent-harbor/webui-shared/components/inbox/InboxChips';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';
import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';
import {
  hasSession,
  inboxItemExplanation,
  inboxItemKey,
  inboxItemTitle,
} from '@agent-harbor/webui-shared/viewmodel/inbox-vm';

import { BrowsePageFrame } from '../../components/browse-page/BrowsePageFrame';
import {
  CardList,
  CardListSkeleton,
  cardDomId,
  focusCardControl,
} from '../../components/browse-page/CardList';
import { ChangesSidebar } from '../../components/changes-sidebar/ChangesSidebar';
import { indexingText } from '../../components/common/InboxNavigation';
import { InboxIndicators } from '../../components/inbox/InboxIndicators';
import { InboxCardBody, InboxPeek } from './InboxCardBody';
import type { InboxCard, InboxPageVM } from './inbox-page-vm';

/** "on <server>": the server an item is on, in a merged inbox. */
function onServer(server: string): string {
  return format(
    t({ comment: 'server is the name of a connected Agent Harbor server' })`on ${server}`,
  );
}

/** The chips above a card's summary: priority, the cache's warmth, a card that no longer waits. */
function CardChips(props: { card: InboxCard; serverNowMs: number; compact?: boolean }) {
  return (
    <div class="flex min-h-[1.125rem] flex-wrap items-center gap-1.5">
      <PriorityChip priority={props.card.item.effectivePriority} />
      <WarmthChip
        warmth={props.card.item.cacheWarmth}
        serverNowMs={props.serverNowMs}
        compact={props.compact ?? false}
      />
      <Show when={!props.card.waiting}>
        <span class="chip chip-neutral" data-testid="inbox-page-card-left">
          {format(t`No longer waiting`)}
        </span>
      </Show>
    </div>
  );
}

/** One waiting item's card: its header, its kind's form (or its summary), its peek. */
function ItemCard(props: { card: InboxCard; vm: InboxPageVM }): JSX.Element {
  const vm = props.vm;
  const item = () => props.card.item;
  const key = () => inboxItemKey(item());
  const sessionItem = () => {
    const current = item();
    return hasSession(current) ? current : undefined;
  };
  return (
    <div class={`flex min-w-0 flex-col gap-2 text-sm ${props.card.waiting ? '' : 'text-muted'}`}>
      <div class="flex min-w-0 items-center gap-2">
        <CardChips card={props.card} serverNowMs={vm.serverNow()} compact />
        {/* The task page's address, so a middle click or "open in new tab"
            opens it; a plain click focuses the card and fills the right
            sidebar (the operator: links inside a card use the right column). */}
        <a
          href={vm.itemHref(item())}
          class="min-w-0 truncate rounded font-medium text-heading transition-colors hover:text-brand focus-ring"
          dir="auto"
          data-testid="inbox-page-card-link"
          onClick={event => {
            if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey) return;
            event.preventDefault();
            event.stopPropagation();
            vm.open(key());
          }}
        >
          {inboxItemTitle(item())}
        </a>
        <Show when={item().server}>
          {server => (
            <span class="flex-none font-mono text-xs text-muted">{onServer(server())}</span>
          )}
        </Show>
        {/* The originating session and the tags (INBP-17). */}
        <InboxIndicators item={item()} search={vm.search()} onSearch={vm.openSearch} />
        <span class="ms-auto flex flex-none items-center gap-1">
          {/* Peek shows a session's latest activity; an item no session raised has none. */}
          <Show when={sessionItem()}>
            <button
              type="button"
              class="btn btn-ghost btn-sm focus-ring"
              aria-expanded={vm.peek() === key()}
              data-testid="inbox-card-peek-toggle"
              onClick={event => {
                event.stopPropagation();
                vm.togglePeek(key());
              }}
            >
              {format(t({ ctx: 'verb' })`Peek`)}
            </button>
          </Show>
          <Show when={!vm.isAnswered(key())}>
            <button
              type="button"
              class="btn btn-ghost btn-sm focus-ring"
              aria-expanded={vm.isExpanded(key())}
              data-testid="inbox-card-expand"
              onClick={event => {
                event.stopPropagation();
                vm.setExpanded(key(), !vm.isExpanded(key()));
              }}
            >
              {vm.isExpanded(key())
                ? format(t({ ctx: 'verb' })`Collapse`)
                : format(t({ ctx: 'verb' })`Expand`)}
            </button>
          </Show>
        </span>
      </div>
      <InboxCardBody vm={vm} card={props.card} />
      <Show when={vm.peek() === key() && sessionItem()}>
        {session => <InboxPeek vm={vm} item={session()} />}
      </Show>
    </div>
  );
}

/** The right sidebar: the focused item, then its session's changes (when a session raised it). */
function Contents(props: { vm: InboxPageVM }): JSX.Element {
  const vm = props.vm;
  const focusedKey = () => {
    const focused = vm.focused();
    return focused ? inboxItemKey(focused.item) : undefined;
  };
  return (
    <Show
      // Keyed on the item, so a refresh updates the item in place and the
      // changes sidebar is built once per focused session.
      when={focusedKey()}
      fallback={
        <section class="px-4 py-3" aria-label={format(t`Contents`)} data-testid="inbox-page-detail">
          <Show when={vm.loaded()}>
            <p class="py-2 text-xs text-secondary">
              {format(
                t({
                  comment: 'j and k are keyboard keys and stay as they are',
                })`Select an item, or move with j and k.`,
              )}
            </p>
          </Show>
        </section>
      }
      keyed
    >
      {key => (
        <section
          class="flex h-full min-h-0 flex-col"
          aria-label={format(t`Contents`)}
          data-testid="inbox-page-detail"
        >
          <Show when={vm.cardFor(key)}>{card => <FocusedItem vm={vm} card={card()} />}</Show>
          {/* The session's changes, as the task page's right sidebar shows them. */}
          <Show when={vm.cardFor(key)?.item.session?.id}>
            {sessionId => (
              <ChangesSidebar
                class="min-h-0 flex-1"
                api={vm.changes}
                scope={{ kind: 'branch', sessionId: sessionId() }}
                onOpenSession={id => vm.openSessionId(id)}
              />
            )}
          </Show>
        </section>
      )}
    </Show>
  );
}

/** The focused item at the top of the right sidebar: why it waits, its question, its actions. */
function FocusedItem(props: { vm: InboxPageVM; card: InboxCard }): JSX.Element {
  const vm = props.vm;
  const item = () => props.card.item;
  return (
    <article
      class="flex max-h-[50%] flex-none flex-col gap-2 overflow-y-auto border-b border-bdr-subtle px-4 py-3"
      data-testid="inbox-page-item"
      data-session-id={item().session?.id}
      data-item-key={inboxItemKey(item())}
    >
      <CardChips card={props.card} serverNowMs={vm.serverNow()} />
      <h2 class="text-base font-semibold leading-snug text-heading">
        <span dir="auto">{inboxItemTitle(item())}</span>
        <Show when={item().server}>
          {server => (
            <span class="ms-2 font-mono text-xs font-normal text-muted">{onServer(server())}</span>
          )}
        </Show>
      </h2>
      <InboxIndicators item={item()} search={vm.search()} onSearch={vm.openSearch} />
      <InboxExplanation vm={vm} card={props.card} />
      <Show when={item().question}>
        {question => <Markdown source={question()} class="text-sm" />}
      </Show>
      <div class="flex items-center gap-2 pt-1">
        <button
          type="button"
          class="btn btn-primary btn-sm focus-ring"
          onClick={() => vm.openSession(item())}
          data-testid="inbox-page-open-session"
        >
          {item().kind === 'unreviewed_note' ? format(t`Review the note`) : format(t`Open session`)}
        </button>
      </div>
    </article>
  );
}

function InboxExplanation(props: { vm: InboxPageVM; card: InboxCard }): JSX.Element {
  const text = () => {
    if (props.card.waiting) {
      const position = props.card.item.position;
      const explanation = inboxItemExplanation(props.card.item, props.vm.serverNow());
      return format(
        t({
          comment: "position is the item's place in the inbox order; explanation says why it waits",
        })`${position}. in the inbox · ${explanation}`,
      );
    }
    return props.card.item.kind === 'unreviewed_note'
      ? format(t`No longer waiting: the note was reviewed or deleted.`)
      : format(t`No longer waiting: answered, or the session ended.`);
  };
  return <p class="text-xs text-secondary">{text()}</p>;
}

export function InboxPageView(props: { vm: InboxPageVM }): JSX.Element {
  const vm = props.vm;
  const total = () => vm.cards().filter(card => card.waiting).length;
  let searchField: HTMLInputElement | undefined;
  // The field's text: applied to `?q=` as typed (150 ms) and on Enter (INBP-14).
  const [typed, setTyped] = createSignal(vm.search());
  // The search the field itself last applied: its echo through the URL is not
  // an outside change.
  let applied = vm.search();
  // The URL changed from outside the field (a pill, Clear search, the
  // browser's Back): the field follows. Only a change of the search itself
  // re-syncs the field, never the field's own keystrokes, and the echo of the
  // field's own commit is skipped, so text typed while the debounce runs, or
  // after it applied, is never reset.
  let debounce: ReturnType<typeof setTimeout> | undefined;
  createEffect(
    on(
      () => vm.search(),
      query => {
        if (query === applied) return;
        if (debounce) {
          clearTimeout(debounce);
          debounce = undefined;
        }
        applied = query;
        if (query !== untrack(typed).trim()) setTyped(query);
      },
      { defer: true },
    ),
  );
  const applyTyped = (text: string) => {
    if (debounce) clearTimeout(debounce);
    debounce = undefined;
    const query = text.trim();
    if (query !== vm.search()) {
      applied = query;
      vm.setSearch(text);
    }
  };
  onCleanup(() => debounce && clearTimeout(debounce));
  const countText = () => {
    if (!vm.searchActive()) {
      const count = total();
      return format(tn('{$count} waiting', '{$count} waiting', { count }));
    }
    const { index, total: matching } = vm.walkPosition();
    return index > 0
      ? format(
          t({
            comment: "index is the focused card's place among the cards matching the search",
          })`${index} of ${matching} matching`,
        )
      : (() => {
          const count = matching;
          return format(tn('{$count} matching', '{$count} matching', { count }));
        })();
  };
  const indexing = createMemo(() => (vm.loaded() ? indexingText(vm.completeness()) : null));
  const cardByKey = createMemo(() => new Map(vm.cards().map(c => [inboxItemKey(c.item), c])));

  // After an answer the keyboard moves to the next card's first control
  // (INBP-10), once that card is drawn.
  createEffect(() => {
    const next = vm.focusFormOf();
    if (!next) return;
    const frame = requestAnimationFrame(() => {
      focusCardControl(document.getElementById(cardDomId('inbox', next)));
      vm.formFocused();
    });
    onCleanup(() => cancelAnimationFrame(frame));
  });

  const listing = (
    <section
      class="flex min-h-0 min-w-0 flex-1 flex-col"
      aria-label={format(t`Inbox`)}
      data-testid="inbox-page-center"
    >
      {/*
        One toolbar row of fixed height (the left sidebar's header block): the
        count, the read's state, and the control that applies a held refresh.
        Its height never changes, so nothing it shows moves the cards.
      */}
      <div class="flex h-12 flex-none items-center gap-3 border-b border-bdr-subtle px-inset-panel">
        {/* The search (INBP-14): tag or session, `?q=`. */}
        <span class="relative flex w-60 max-w-full flex-none items-center">
          <input
            ref={searchField}
            type="search"
            class="h-7 w-full rounded border border-bdr-subtle bg-transparent ps-2 pe-6 text-xs focus:border-brand focus:outline-none"
            placeholder={format(t`Search tag or session`)}
            aria-label={format(t`Search the inbox by tag or session`)}
            value={typed()}
            data-testid="inbox-page-search"
            onInput={event => {
              const text = event.currentTarget.value;
              setTyped(text);
              if (debounce) clearTimeout(debounce);
              debounce = setTimeout(() => applyTyped(text), 150);
            }}
            onKeyDown={event => {
              if (event.key === 'Enter') {
                event.preventDefault();
                applyTyped(event.currentTarget.value);
              } else if (event.key === 'Escape' && event.currentTarget.value !== '') {
                event.preventDefault();
                event.stopPropagation();
                setTyped('');
                applyTyped('');
              }
            }}
          />
          <Show when={typed() !== ''}>
            <button
              type="button"
              class="absolute end-1 inline-flex h-5 w-5 items-center justify-center rounded text-muted hover:text-heading focus-ring"
              aria-label={format(t`Clear search`)}
              data-testid="inbox-page-search-clear"
              onClick={() => {
                setTyped('');
                applyTyped('');
                searchField?.focus();
              }}
            >
              ×
            </button>
          </Show>
        </span>
        <span
          class="flex-none whitespace-nowrap font-mono text-[11px] tabular-nums text-secondary"
          data-testid="inbox-page-count"
        >
          <Show when={vm.loaded()}>{countText()}</Show>
        </span>
        {/* Back / Next through the cards walked (INBP-15). */}
        <span class="flex flex-none items-center gap-1">
          <button
            type="button"
            class="btn btn-ghost btn-sm focus-ring"
            disabled={!vm.canBack()}
            onClick={() => vm.back()}
            data-testid="inbox-page-back"
          >
            {format(t({ ctx: 'inbox navigation' })`‹ Back`)}
          </button>
          <button
            type="button"
            class="btn btn-ghost btn-sm focus-ring"
            disabled={!vm.canNext()}
            onClick={() => vm.next()}
            data-testid="inbox-page-next"
          >
            {format(t({ ctx: 'inbox navigation' })`Next ›`)}
          </button>
        </span>
        <span
          class="min-w-0 flex-1 truncate text-xs text-muted"
          role="status"
          data-testid="inbox-page-status"
        >
          <Switch>
            <Match when={vm.loaded() && vm.error()}>
              {error => (
                <span class="text-status-waiting-text" title={error()}>
                  {(() => {
                    const reason = error();
                    return format(
                      t({
                        comment: 'reason is why the last inbox read failed',
                      })`Not refreshed: ${reason}`,
                    );
                  })()}
                </span>
              )}
            </Match>
            <Match when={vm.degraded().length > 0}>
              {(() => {
                const unread = vm.degraded();
                const count = unread.length;
                const servers = unread.map(d => d.server).join(', ');
                return format(
                  tn(
                    '{$servers} could not be read: their items are not shown.',
                    '{$servers} could not be read: their items are not shown.',
                    { count, servers },
                  ),
                );
              })()}
            </Match>
            <Match when={indexing()}>{text => text()}</Match>
          </Switch>
        </span>
        <Show when={vm.loaded() && vm.error()}>
          <button
            type="button"
            class="btn btn-ghost btn-sm flex-none focus-ring"
            onClick={() => void vm.refresh()}
            data-testid="inbox-page-retry"
          >
            {format(t`Retry`)}
          </button>
        </Show>
        <button
          type="button"
          class="btn btn-ghost btn-sm flex-none focus-ring"
          aria-pressed={vm.expandAll()}
          onClick={() => vm.setExpandAll(!vm.expandAll())}
          data-testid="inbox-page-expand-all"
        >
          {vm.expandAll() ? format(t`Collapse all`) : format(t`Expand all`)}
        </button>
        <Show when={vm.pendingLabel()}>
          {label => (
            <button
              type="button"
              class="btn btn-secondary btn-sm flex-none focus-ring"
              onClick={() => vm.applyPending()}
              aria-label={(() => {
                const changes = label();
                return format(
                  t({
                    comment:
                      'changes lists what a held read changed, such as "2 new · order changed"',
                  })`Show the current order: ${changes}`,
                );
              })()}
              data-testid="inbox-page-apply"
            >
              {label()}
            </button>
          )}
        </Show>
      </div>

      <div class="min-h-0 flex-1 scroll-py-inset-panel overflow-y-auto p-inset-panel">
        <Switch>
          <Match when={!vm.loaded() && vm.error()}>
            {error => (
              <div
                class="mx-auto flex max-w-md flex-col items-center gap-2 py-16 text-center"
                role="status"
                data-testid="inbox-page-error"
              >
                <h2 class="text-sm font-semibold text-heading">
                  {format(t`The inbox could not be read`)}
                </h2>
                <p class="text-xs leading-relaxed text-secondary">
                  {(() => {
                    const reason = error();
                    return format(
                      t({
                        comment: 'reason is why the inbox read failed',
                      })`The request failed: ${reason}`,
                    );
                  })()}
                </p>
                <button
                  type="button"
                  class="btn btn-secondary mt-2 focus-ring"
                  onClick={() => void vm.refresh()}
                  data-testid="inbox-page-retry"
                >
                  {format(t`Retry`)}
                </button>
              </div>
            )}
          </Match>
          <Match when={vm.loading()}>
            <CardListSkeleton testId="inbox-page-loading" layout="column" />
          </Match>
          <Match when={vm.noMatches()}>
            {/* The empty match (INBP-16). */}
            <div
              class="mx-auto flex max-w-md flex-col items-center gap-2 py-16 text-center"
              role="status"
              data-testid="inbox-page-no-match"
            >
              <h2 class="text-sm font-semibold text-heading">
                {(() => {
                  const query = vm.search();
                  return format(
                    t({
                      comment: 'query is what the person searched for',
                    })`No waiting item matches ${query}`,
                  );
                })()}
              </h2>
              <button
                type="button"
                class="btn btn-secondary mt-2 focus-ring"
                onClick={() => vm.clearSearch()}
                data-testid="inbox-page-clear-search"
              >
                {format(t`Clear search`)}
              </button>
            </div>
          </Match>
          <Match when={vm.cards().length === 0}>
            <div
              class="mx-auto flex max-w-md flex-col items-center gap-1 py-16 text-center"
              role="status"
              data-testid="inbox-page-empty"
            >
              <h2 class="text-sm font-semibold text-heading">{format(t`Nothing waits for you`)}</h2>
              <p class="text-xs text-secondary">
                {format(t`New items show here; the list is read again every minute.`)}
              </p>
            </div>
          </Match>
        </Switch>
        <CardList
          keys={vm.keys()}
          selected={vm.selected()}
          idPrefix="inbox"
          label={format(t`Waiting for you`)}
          testId="inbox-page-list"
          cardTestId="inbox-page-card"
          hidden={vm.cards().length === 0}
          layout="column"
          loading={vm.loading()}
          onSelect={key => vm.open(key)}
          onKey={vm.onKey}
          onFocusFilter={() => searchField?.focus()}
          card={key => (
            <Show when={cardByKey().get(key)}>{card => <ItemCard card={card()} vm={vm} />}</Show>
          )}
          cardAttributes={key => {
            const session = cardByKey().get(key)?.item.session?.id;
            return { 'data-item-key': key, ...(session ? { 'data-session-id': session } : {}) };
          }}
        />
      </div>
    </section>
  );

  return (
    <BrowsePageFrame
      shell={vm}
      title={format(t`Inbox`)}
      testId="inbox"
      rightToggleLabel={format(t`Toggle the item's contents sidebar`)}
      center={listing}
      contents={<Contents vm={vm} />}
    />
  );
}
