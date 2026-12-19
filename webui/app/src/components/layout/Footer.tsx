/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Footer — Keyboard shortcuts bar matching agent-harbor.com style.
 *
 * Two groups (the operator, 2026-11-19: "important global shortcuts go to the
 * left, changing contextual shortcuts go to the right"): at the left the
 * inbox's bell and `⌥] Next in inbox` (the page's bar puts them there), then
 * `⌘N New conversation` and `⌘? All shortcuts`; right-aligned, the hints of
 * the focused element. Every shortcut shown is a button that runs the same
 * registry entry as its key (status-bar-shortcuts.tsx). As the window narrows
 * the hints go first, then New conversation, then All shortcuts; the bell and
 * Next stay. The row never wraps.
 *
 * Design matches the footer from the TaskManager demo:
 * - Monospace text at the status bar's base size, 12 px (the operator, 2026-11-19: the
 *   9 px shortcuts were too small), as the inbox group
 * - Simple inline layout with bold key names
 * - Terminal-style dark background
 *
 * M5: Also displays token usage from TurnComplete events when a session
 * is being viewed. Shows "Context: X%" with color coding:
 * - success (green): 0-79% (low usage)
 * - warning (orange): 80-94% (approaching limit)
 * - error (red): 95-100% (near/at limit)
 * Token details (input/output breakdown) are shown in a title tooltip on hover.
 */
import { For, Show, createEffect, createMemo, createSignal, onCleanup, onMount } from 'solid-js';
import {
  anchoredPopupPosition,
  anchoredPopupStyle,
  followAnchor,
  type AnchoredPopupPosition,
} from '@agent-harbor/webui-shared/lib/popup-position';
import { useLocation } from '@solidjs/router';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { BLANK_DRAFT, useDrafts } from '../../contexts/DraftContext';
import { useFocus } from '../../contexts/FocusContext';
import { useTokenUsageContext } from '../../contexts/TokenUsageContext';
import { StatusBarInbox, keyLabel } from '../common/InboxNavigation';
import { verbosityKeyLabel } from '../task-details/VerbosityControl';
import {
  ShortcutButton,
  isTextField,
  pressKey,
  type HintKey,
  type StatusBarShortcut,
} from './status-bar-shortcuts';
import { TRAFFIC_KEYS } from '../llm-traffic/traffic-keys';
import {
  SEARCH_BOX_SHORTCUTS,
  searchShortcutKeys,
} from '@agent-harbor/webui-shared/lib/search-shortcuts';

export interface FooterProps {
  /**
   * Receives the element that takes a page's status bar (PageStatusBar's
   * StatusBarSlotContext): the footer and the page's bar are then ONE row,
   * the page's chips at the right, before the hints.
   */
  slotRef?: (element: HTMLElement) => void;
  /** Receives the element at the left edge that takes the page's inbox (its bell and Next). */
  inboxSlotRef?: (element: HTMLElement) => void;
  /** Receives the element of the left group that takes a page's `start` chips. */
  startSlotRef?: (element: HTMLElement) => void;
  /** Whether a page's bar is in the slot: the hints give way to it as the window narrows. */
  pageBar?: boolean;
}

/** The contexts the hints follow (the focused element's kind). */
type FooterContext = 'draft-task' | 'task-feed' | 'composer' | 'default';

/** Whether the `keydown` asks for the full shortcut list: ⌘? / Ctrl+? (Shift+/ on most layouts). */
const isAllShortcutsKey = (event: KeyboardEvent) =>
  (event.metaKey || event.ctrlKey) &&
  (event.key === '?' || (event.code === 'Slash' && event.shiftKey));

export const Footer = (props: FooterProps = {}) => {
  const { createDraft } = useDrafts();
  const { focusState } = useFocus();
  const { tokenUsage } = useTokenUsageContext();
  const location = useLocation();
  const [isMac, setIsMac] = createSignal(false);
  const [helpOpen, setHelpOpen] = createSignal(false);
  // The element the contextual hints act on: the last one focused outside the
  // bar (a hint activated from the keyboard has the focus itself).
  const [focusTarget, setFocusTarget] = createSignal<HTMLElement | null>(null);
  let footer: HTMLElement | undefined;
  let helpButton: HTMLButtonElement | undefined;
  let helpPanel: HTMLDivElement | undefined;

  // Ctrl+M ("Message manager") is only meaningful on the task-details
  // route where the SessionBreadcrumbs renders the manager-chevron popup.
  const isTaskDetailsRoute = createMemo(() => /^\/tasks\/[^/]+/.test(location.pathname));

  const modKey = () => (isMac() ? '⌘' : 'Ctrl+');
  const modAria = () => (isMac() ? 'Meta' : 'Control');

  const handleNewDraft = async () => {
    if (!import.meta.env.PROD) {
      console.log('[Footer] New Task button clicked');
    }

    const created = await createDraft(BLANK_DRAFT);

    if (!import.meta.env.PROD) {
      console.log('[Footer] Draft creation result:', created);
    }
  };

  // The panel opens above its trigger (or the bar, when the trigger is
  // hidden at this width), 448 px wide (POP-7, POP-11).
  const [helpPosition, setHelpPosition] = createSignal<AnchoredPopupPosition>();
  const helpAnchor = () =>
    helpButton && helpButton.getClientRects().length > 0 ? helpButton : footer;
  createEffect(() => {
    if (!helpOpen()) return;
    const placeHelp = () => {
      const anchor = helpAnchor();
      if (anchor)
        setHelpPosition(anchoredPopupPosition(anchor, 448, { side: 'above', bar: footer }));
    };
    placeHelp();
    onCleanup(followAnchor(helpAnchor, placeHelp));
  });

  const closeHelp = (restoreFocus: boolean) => {
    setHelpOpen(false);
    if (restoreFocus) helpButton?.focus();
  };

  // The global group: the registry entries the keys and the buttons share.
  const newConversation: StatusBarShortcut = {
    id: 'new-conversation',
    get keys() {
      return `${modKey()}N`;
    },
    get ariaKeys() {
      return `${modAria()}+N`;
    },
    // "New conversation", for consistency (the operator, 2026-11-19); it still drafts a task.
    get label() {
      return format(t`New conversation`);
    },
    run: () => void handleNewDraft(),
  };
  const allShortcuts: StatusBarShortcut = {
    id: 'all-shortcuts',
    get keys() {
      return `${modKey()}?`;
    },
    get ariaKeys() {
      return `${modAria()}+?`;
    },
    get label() {
      return format(t`All shortcuts`);
    },
    run: () => (helpOpen() ? closeHelp(true) : setHelpOpen(true)),
  };

  onMount(() => {
    if (typeof window === 'undefined') {
      return;
    }

    setIsMac(navigator.platform.toUpperCase().indexOf('MAC') >= 0);

    const handleShortcut = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && helpOpen()) {
        event.preventDefault();
        closeHelp(true);
        return;
      }
      if (isAllShortcutsKey(event)) {
        event.preventDefault();
        allShortcuts.run();
        return;
      }
      if (!(event.metaKey || event.ctrlKey)) {
        return;
      }

      if (event.key.toLowerCase() !== 'n') {
        return;
      }

      const target = event.target;
      if (target && target instanceof window.HTMLElement) {
        const tagName = target.tagName?.toLowerCase();
        const isEditable =
          tagName === 'input' || tagName === 'textarea' || target.isContentEditable;
        if (isEditable) {
          return;
        }
      }

      event.preventDefault();
      newConversation.run();
    };

    // The hints' target follows the focus outside the bar; it is dropped when
    // the focus leaves for nowhere (a click on the page's background). Seed it
    // from `document.activeElement` on mount so an auto-focused composer (such
    // as the new-conversation page's input) shows its contextual hints at once.
    const inBar = (node: EventTarget | null) => node instanceof Node && !!footer?.contains(node);
    const syncActiveFocus = () => {
      const active = document.activeElement;
      if (active instanceof HTMLElement && active !== document.body && !inBar(active)) {
        setFocusTarget(active);
      }
    };
    syncActiveFocus();
    queueMicrotask(syncActiveFocus);
    const onFocusIn = (event: FocusEvent) => {
      if (event.target instanceof HTMLElement && !inBar(event.target)) {
        setFocusTarget(event.target);
      }
    };
    const onFocusOut = (event: FocusEvent) => {
      if (!event.relatedTarget && !inBar(event.target)) setFocusTarget(null);
    };
    const onPointer = (event: PointerEvent) => {
      if (!helpOpen()) return;
      const node = event.target as Node;
      if (helpPanel?.contains(node) || helpButton?.contains(node)) return;
      setHelpOpen(false);
    };

    window.addEventListener('keydown', handleShortcut);
    document.addEventListener('focusin', onFocusIn);
    document.addEventListener('focusout', onFocusOut);
    document.addEventListener('pointerdown', onPointer);
    onCleanup(() => {
      window.removeEventListener('keydown', handleShortcut);
      document.removeEventListener('focusin', onFocusIn);
      document.removeEventListener('focusout', onFocusOut);
      document.removeEventListener('pointerdown', onPointer);
    });
  });

  const resolvedAgentCount = createMemo(() => focusState().focusedDraftAgentCount);

  const footerContext = createMemo((): FooterContext => {
    const state = focusState();
    // The instructions composer (ComposerField) on any page (WAC-AREQ1).
    const target = focusTarget();
    if (target?.isConnected && target.closest('[data-composer-field]')) {
      return state.focusedElement === 'draft-textarea' ? 'draft-task' : 'composer';
    }

    switch (state.focusedElement) {
      case 'draft-textarea':
        return 'draft-task';
      case 'session-card':
        return 'task-feed';
      default:
        return 'default';
    }
  });

  const enterLabel = (context: FooterContext) => {
    switch (context) {
      case 'draft-task': {
        const agentCount = resolvedAgentCount() ?? 0;
        return agentCount > 1 ? format(t`Launch agents`) : format(t`Launch draft`);
      }
      case 'task-feed':
        return format(t`View details`);
      case 'composer':
        return focusTarget()?.closest('[data-send-and-stay]')
          ? format(t`Send and open`)
          : format(t({ ctx: 'verb' })`Send`);
      default:
        return format(t({ ctx: 'verb' })`Go`);
    }
  };

  // The contextual hints: each presses its key on the focused element, and
  // applies only while there is one (Shift+Enter and Tab: a text field).
  const hasTarget = () => {
    const target = focusTarget();
    return !!target && target.isConnected;
  };
  const targetEdits = () => {
    const target = focusTarget();
    return !!target && target.isConnected && (isTextField(target) || target.isContentEditable);
  };
  const press = (key: HintKey) => () => {
    const target = focusTarget();
    if (target?.isConnected) pressKey(target, key);
  };
  const navigate: StatusBarShortcut = {
    id: 'navigate',
    keys: '↑↓',
    ariaKeys: 'ArrowUp ArrowDown',
    get label() {
      return format(t({ ctx: 'verb' })`Navigate`);
    },
    run: press({ key: 'ArrowDown', code: 'ArrowDown' }),
    enabled: hasTarget,
    keepsFocus: true,
  };
  const enter = (context: FooterContext): StatusBarShortcut => ({
    id: 'enter',
    keys: 'Enter',
    ariaKeys: 'Enter',
    label: enterLabel(context),
    run: press({ key: 'Enter', code: 'Enter' }),
    enabled: hasTarget,
    keepsFocus: true,
  });
  const newline: StatusBarShortcut = {
    id: 'newline',
    keys: 'Shift+Enter',
    ariaKeys: 'Shift+Enter',
    get label() {
      return format(t`Insert newline`);
    },
    run: press({ key: 'Enter', code: 'Enter', shiftKey: true }),
    enabled: targetEdits,
    keepsFocus: true,
  };
  const nextField: StatusBarShortcut = {
    id: 'next-field',
    keys: 'Tab',
    ariaKeys: 'Tab',
    get label() {
      return format(t`Next field`);
    },
    run: press({ key: 'Tab', code: 'Tab' }),
    enabled: hasTarget,
    keepsFocus: true,
  };
  const messageManager: StatusBarShortcut = {
    id: 'message-manager',
    get keys() {
      return `${modKey()}M`;
    },
    get ariaKeys() {
      return `${modAria()}+M`;
    },
    get label() {
      return format(t`Message manager`);
    },
    // The page's own Ctrl+M listener, which ignores presses in text fields.
    run: () =>
      pressKey(document.body, { key: 'm', code: 'KeyM', ctrlKey: !isMac(), metaKey: isMac() }),
  };

  const sendAndStayComposer = (): HTMLElement | null => {
    const focused = focusTarget();
    if (focused?.isConnected) {
      if (focused.closest('[data-composer-field]')) {
        return focused.closest<HTMLElement>('[data-send-and-stay]');
      }
      const own = focused.closest<HTMLElement>('[data-send-and-stay]');
      if (own) return own;
    }
    // Re-evaluate on route transitions (e.g. `/` ↔ `/c/:id`).
    void location.pathname;
    if (typeof document === 'undefined') return null;
    return document.querySelector<HTMLElement>('[data-send-and-stay]');
  };

  // Ctrl+Enter / ⌘+Enter on the new-conversation page: send in background (WHOME-AREQ10).
  const sendAndStay: StatusBarShortcut = {
    id: 'send-and-stay',
    get keys() {
      return `${modKey()}Enter`;
    },
    get ariaKeys() {
      return `${modAria()}+Enter`;
    },
    get label() {
      return format(t`Send in background`);
    },
    run: () => {
      const focused = focusTarget();
      const composer = sendAndStayComposer();
      const target = focused?.closest('[data-send-and-stay]')
        ? focused
        : (composer?.querySelector<HTMLElement>('textarea, [contenteditable="true"]') ?? composer);
      if (target?.isConnected) {
        pressKey(target, { key: 'Enter', code: 'Enter', ctrlKey: !isMac(), metaKey: isMac() });
      }
    },
    enabled: () => !!sendAndStayComposer(),
    keepsFocus: true,
  };

  const contextHints = (context: FooterContext): StatusBarShortcut[] => {
    switch (context) {
      case 'composer':
        return [
          enter(context),
          ...(focusTarget()?.closest('[data-send-and-stay]') ? [sendAndStay] : []),
          newline,
        ];
      case 'task-feed':
        return [navigate, enter(context)];
      case 'draft-task':
        return [enter(context), newline, nextField];
      default:
        return [
          navigate,
          enter(context),
          ...(isTaskDetailsRoute() ? [messageManager] : []),
          ...(sendAndStayComposer() ? [sendAndStay] : []),
        ];
    }
  };
  const hints = createMemo(() => contextHints(footerContext()));

  // The full list (⌘?): the global keys, then each context's.
  const helpGroups = createMemo(() => [
    {
      title: format(t`Everywhere`),
      rows: [
        { keys: keyLabel(']'), label: format(t`Next in inbox`) },
        { keys: keyLabel('['), label: format(t`Previous in inbox`) },
        { keys: newConversation.keys, label: newConversation.label },
        // The top bar search box's (HSS-AREQ9), from their one registry.
        ...SEARCH_BOX_SHORTCUTS.map(shortcut => ({
          keys: searchShortcutKeys(shortcut, isMac()),
          label: shortcut.label,
        })),
        { keys: allShortcuts.keys, label: allShortcuts.label },
      ],
    },
    {
      title: format(t`Task list`),
      rows: contextHints('task-feed').map(({ keys, label }) => ({ keys, label })),
    },
    {
      title: format(t({ ctx: 'noun' })`Draft`),
      rows: contextHints('draft-task').map(({ keys, label }) => ({ keys, label })),
    },
    {
      // The instructions composer on every page (WebUI-PRD "Task Launch Keyboard Shortcuts").
      title: format(t`Composer`),
      rows: [
        { keys: 'Enter', label: format(t`Send (with a completion menu open: insert the row)`) },
        { keys: sendAndStay.keys, label: format(t`Send in background (new conversation page)`) },
        { keys: 'Shift+Enter', label: format(t`Insert newline`) },
        {
          keys: '↑ ↓',
          label: format(t`Choose a completion; in an empty composer, earlier prompts`),
        },
        { keys: 'Tab', label: format(t`Complete (shared part, then the shortest)`) },
        { keys: 'Esc', label: format(t`Close the completion menu`) },
        {
          keys: '@ / `',
          label: format(t`Complete files, workflows or commands, shell commands`),
        },
      ],
    },
    {
      title: format(t`Task page`),
      rows: [
        { keys: messageManager.keys, label: messageManager.label },
        { keys: verbosityKeyLabel(), label: format(t`Activity verbosity (cycle)`) },
      ],
    },
    {
      // LTV-AREQ6: the keys the LLM view and the terminal view share.
      title: format(t`LLM view`),
      rows: TRAFFIC_KEYS.map(({ label, help }) => ({ keys: label, label: help })),
    },
  ]);

  /**
   * Maps the semantic usage level from TokenUsageVM to a Tailwind CSS color class.
   *
   * Thresholds (from M5 spec):
   * - low (0-79%):    green — safe usage
   * - medium (80-94%): orange — approaching limit
   * - high (95-100%):  red — near/at limit
   */
  const tokenUsageColorClass = createMemo(() => {
    const usage = tokenUsage();
    if (!usage) return '';

    switch (usage.usageLevel) {
      case 'high':
        return 'text-status-error-text';
      case 'medium':
        return 'text-status-warning-text';
      case 'low':
      default:
        return 'text-status-success-text';
    }
  });

  return (
    <footer
      ref={footer}
      class={`
        flex h-8 min-w-0 flex-none flex-nowrap items-center gap-x-4 overflow-hidden whitespace-nowrap
        border-t border-bdr-subtle bg-surface-chrome px-3 font-mono text-xs text-muted sm:px-4
      `}
      role="contentinfo"
      aria-label={format(t`Keyboard shortcuts`)}
      data-testid="app-footer"
      data-page-bar={props.pageBar ? '' : undefined}
    >
      {/* Left: the global group. The inbox (the bell and Next in inbox) is the
          page's bar's, or the footer's own on a page with no bar; it stays to
          the last as the window narrows. */}
      <div
        role="toolbar"
        aria-label={format(t`Global shortcuts`)}
        class="flex h-full min-w-0 flex-none items-center gap-3"
        data-testid="app-footer-left"
      >
        {/* A page with no bar of its own (Settings, Arena, Leaderboard...)
            still has the inbox here, at the same place as on every other
            page: no top bar carries inbox controls (one inbox, in the status
            bar, on every page). */}
        <Show when={!props.pageBar}>
          <div
            class="flex h-full flex-none items-center font-sans text-[11px]"
            data-testid="app-footer-own-inbox"
          >
            <StatusBarInbox />
          </div>
        </Show>
        <div
          ref={element => props.inboxSlotRef?.(element)}
          class="flex h-full flex-none items-center font-sans empty:hidden"
          data-testid="app-footer-inbox"
        />
        <ShortcutButton
          shortcut={newConversation}
          display={props.pageBar ? 'hidden md:inline-flex' : 'hidden sm:inline-flex'}
        />
        <ShortcutButton
          shortcut={allShortcuts}
          display={props.pageBar ? 'hidden sm:inline-flex' : 'inline-flex'}
          on={helpOpen()}
          ref={element => (helpButton = element)}
        />
        <div
          ref={element => props.startSlotRef?.(element)}
          class="flex h-full min-w-0 items-center font-sans"
          data-testid="app-footer-page-start"
        />
      </div>

      {/* Right-aligned: the page's chips, then the hints of the focused
          element, which go first as the window narrows. */}
      <div
        class="flex h-full min-w-0 flex-1 items-center justify-end gap-x-4"
        data-testid="app-footer-right"
      >
        <div
          ref={element => props.slotRef?.(element)}
          class="flex h-full min-w-0 flex-1 items-center justify-end font-sans"
          data-testid="app-footer-page-bar"
        />
        <div
          class={`hidden flex-none flex-nowrap items-center gap-x-3 whitespace-nowrap ${
            props.pageBar ? 'lg:flex' : 'md:flex'
          }`}
          role="toolbar"
          aria-label={format(t`Keyboard shortcuts`)}
          data-testid="app-footer-context"
        >
          <For each={hints()}>{hint => <ShortcutButton shortcut={hint} />}</For>
        </div>
        <Show when={!props.pageBar && tokenUsage()}>
          {usage => (
            <span
              class={`font-mono font-bold ${tokenUsageColorClass()}`}
              title={usage().tooltipContent}
              aria-label={(() => {
                const percentage = usage().percentage;
                return format(
                  t({
                    comment: 'percentage: a number from 0 to 100',
                  })`Token usage: ${percentage}% of context window used`,
                );
              })()}
              data-testid="footer-token-usage"
            >
              {usage().displayText}
            </span>
          )}
        </Show>
      </div>

      <Show when={helpOpen()}>
        <div
          ref={helpPanel}
          class="popup-surface fixed z-50 flex flex-col overflow-hidden"
          style={helpPosition() ? anchoredPopupStyle(helpPosition()!) : undefined}
          role="dialog"
          aria-label={format(t`All shortcuts`)}
          data-testid="shortcut-help"
        >
          {/* One grid for every group (subgrid), so the key column is as wide
              as the widest key and the labels line up across groups; a label
              wraps rather than running past the edge. The body scrolls with
              a fade while rows are below (.popup-scroll). */}
          <div class="popup-scroll popup-list grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4">
            <For each={helpGroups()}>
              {group => (
                <section class="col-span-2 grid grid-cols-subgrid">
                  <h3 class="popup-section-label col-span-2">{group.title}</h3>
                  <dl class="col-span-2 grid grid-cols-subgrid items-baseline pb-1 ps-2.5 pe-3">
                    <For each={group.rows}>
                      {row => (
                        <>
                          <dt class="py-1">
                            <kbd class="kbd">{row.keys}</kbd>
                          </dt>
                          <dd class="min-w-0 py-1 text-[13px] leading-[1.35] text-primary [overflow-wrap:anywhere]">
                            {row.label}
                          </dd>
                        </>
                      )}
                    </For>
                  </dl>
                </section>
              )}
            </For>
          </div>
        </div>
      </Show>
    </footer>
  );
};
