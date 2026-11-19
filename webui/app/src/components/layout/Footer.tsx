/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Footer — Keyboard shortcuts bar matching agent-harbor.com style.
 *
 * Design matches the footer from the TaskManager demo:
 * - Monospace text at the status bar's base size, 12 px (the operator, 2026-11-19: the
 *   9 px shortcuts were too small), as the inbox group
 * - Simple inline layout with bold key names
 * - Terminal-style dark background
 *
 * M5: Also displays token usage from TurnComplete events when a session
 * is being viewed. Shows "Context: X%" with color coding:
 * - Green (text-green-400): 0-79% (low usage)
 * - Yellow (text-yellow-400): 80-94% (approaching limit)
 * - Red (text-red-400): 95-100% (near/at limit)
 * Token details (input/output breakdown) are shown in a title tooltip on hover.
 */
import { Show, createMemo, createSignal, onCleanup, onMount } from 'solid-js';
import { useLocation } from '@solidjs/router';

import { useDrafts } from '../../contexts/DraftContext';
import { useFocus } from '../../contexts/FocusContext';
import { useTokenUsageContext } from '../../contexts/TokenUsageContext';

export interface FooterProps {
  /**
   * Receives the element that takes a page's status bar (PageStatusBar's
   * StatusBarSlotContext): the footer and the page's bar are then ONE row,
   * the hints at the left, the page's chips and the inbox at the right.
   */
  slotRef?: (element: HTMLElement) => void;
  /** Receives the element of the left group that takes a page's `start` chips. */
  startSlotRef?: (element: HTMLElement) => void;
  /** Whether a page's bar is in the slot: the hints give way to it as the window narrows. */
  pageBar?: boolean;
}

export const Footer = (props: FooterProps = {}) => {
  const { createDraft } = useDrafts();
  const { focusState } = useFocus();
  const { tokenUsage } = useTokenUsageContext();
  const location = useLocation();
  const [isMac, setIsMac] = createSignal(false);

  // Ctrl+M ("Message manager") is only meaningful on the task-details
  // route where the SessionBreadcrumbs renders the manager-chevron popup.
  const isTaskDetailsRoute = createMemo(() => /^\/tasks\/[^/]+/.test(location.pathname));

  onMount(() => {
    if (typeof window === 'undefined') {
      return;
    }

    setIsMac(navigator.platform.toUpperCase().indexOf('MAC') >= 0);

    const handleShortcut = (event: KeyboardEvent) => {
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
      void handleNewDraft();
    };

    window.addEventListener('keydown', handleShortcut);
    onCleanup(() => window.removeEventListener('keydown', handleShortcut));
  });

  const handleNewDraft = async () => {
    if (!import.meta.env.PROD) {
      console.log('[Footer] New Task button clicked');
    }

    const created = await createDraft({
      prompt: '',
      repo: { mode: 'none' },
      agents: [],
      runtime: { type: 'local' },
      delivery: { mode: 'patch' },
    });

    if (!import.meta.env.PROD) {
      console.log('[Footer] Draft creation result:', created);
    }
  };

  const resolvedAgentCount = createMemo(() => focusState().focusedDraftAgentCount);

  const footerContext = createMemo(() => {
    const state = focusState();

    switch (state.focusedElement) {
      case 'draft-textarea':
        return 'draft-task';
      case 'session-card':
        return 'task-feed';
      default:
        return 'default';
    }
  });

  const enterShortcutLabel = createMemo(() => {
    const context = footerContext();

    switch (context) {
      case 'draft-task': {
        const agentCount = resolvedAgentCount() ?? 0;
        return agentCount > 1 ? 'Launch agents' : 'Launch draft';
      }
      case 'task-feed':
        return 'View details';
      default:
        return 'Go';
    }
  });

  const modKey = () => (isMac() ? '⌘' : 'Ctrl');

  /**
   * Maps the semantic usage level from TokenUsageVM to a Tailwind CSS color class.
   *
   * Thresholds (from M5 spec):
   * - low (0-79%):    green — safe usage
   * - medium (80-94%): yellow — approaching limit
   * - high (95-100%):  red — near/at limit
   */
  const tokenUsageColorClass = createMemo(() => {
    const usage = tokenUsage();
    if (!usage) return '';

    switch (usage.usageLevel) {
      case 'high':
        return 'text-status-error';
      case 'medium':
        return 'text-status-warning';
      case 'low':
      default:
        return 'text-status-success';
    }
  });

  return (
    <footer
      class={`
        grid h-8 min-w-0 flex-none grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] items-center gap-x-4
        border-t border-bdr-subtle bg-surface-section px-3 font-mono text-xs text-muted sm:px-4
      `}
      role="contentinfo"
      aria-label="Keyboard shortcuts"
      data-testid="app-footer"
      data-page-bar={props.pageBar ? '' : undefined}
    >
      {/* Three groups, as before 2026-11-19's one-row merge (the operator,
          2026-11-19): the New conversation hint at the left, the context's
          shortcuts in the middle, and at the right the page's bar (its chips
          and the inbox) or the token usage. As the window narrows the page's
          chips go first, then the shortcuts, then the hint; the inbox stays. */}
      <div
        role="toolbar"
        aria-label="Actions"
        class="flex h-full min-w-0 items-center justify-start"
        data-testid="app-footer-left"
      >
        <button
          onClick={() => void handleNewDraft()}
          class={`
            flex-none cursor-pointer whitespace-nowrap font-mono text-xs text-muted transition-colors
            hover:text-brand
            focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
            ${props.pageBar ? 'hidden md:block' : ''}
          `}
          aria-label={`New draft task (${modKey()}+N)`}
        >
          <span class="hidden text-secondary font-bold sm:inline">{modKey()}+N </span>
          {/* "New conversation", for consistency (the operator, 2026-11-19); it still drafts a task. */}
          <span>New conversation</span>
        </button>
        <div
          ref={element => props.startSlotRef?.(element)}
          class="ml-4 flex h-full min-w-0 items-center font-sans"
          data-testid="app-footer-page-start"
        />
      </div>

      {/* Middle - Context-sensitive shortcuts */}
      <div
        class={`hidden flex-none flex-nowrap justify-center gap-x-4 whitespace-nowrap ${
          props.pageBar ? 'lg:flex' : 'sm:flex'
        }`}
        role="toolbar"
        aria-label="Keyboard shortcuts"
        data-testid="app-footer-middle"
      >
        <Show when={footerContext() === 'task-feed'}>
          <span aria-label="Keyboard shortcut: Navigate between tasks">
            <span class="text-secondary font-bold">↑↓</span> Navigate
          </span>
          <span aria-label={`Keyboard shortcut: Enter ${enterShortcutLabel()}`}>
            <span class="text-secondary font-bold">Enter</span> {enterShortcutLabel()}
          </span>
        </Show>

        <Show when={footerContext() === 'draft-task'}>
          <span aria-label={`Keyboard shortcut: Enter ${enterShortcutLabel()}`}>
            <span class="text-secondary font-bold">Enter</span> {enterShortcutLabel()}
          </span>
          <span aria-label="Keyboard shortcut: Shift+Enter inserts a new line">
            <span class="text-secondary font-bold">Shift+Enter</span> Insert newline
          </span>
          <span aria-label="Keyboard shortcut: Tab moves to the next field">
            <span class="text-secondary font-bold">Tab</span> Next field
          </span>
        </Show>

        <Show when={footerContext() === 'default'}>
          <span aria-label="Keyboard shortcut: Navigate between tasks">
            <span class="text-secondary font-bold">↑↓</span> Navigate
          </span>
          <span aria-label={`Keyboard shortcut: Enter ${enterShortcutLabel()}`}>
            <span class="text-secondary font-bold">Enter</span> {enterShortcutLabel()}
          </span>
          <Show when={isTaskDetailsRoute()}>
            <span aria-label={`Keyboard shortcut: ${modKey()}+M message the Manager agent`}>
              <span class="text-secondary font-bold">{modKey()}+M</span> Message manager
            </span>
          </Show>
          <span aria-label="Keyboard shortcut: Ctrl+? for help">
            <span class="text-secondary font-bold">{modKey()}+?</span> Shortcut help
          </span>
        </Show>
      </div>

      {/* Right - the page's status bar (its chips and the inbox), when the page
          has one; else the token usage (M5). */}
      <div class="flex h-full min-w-0 items-center justify-end" data-testid="app-footer-right">
        <div
          ref={element => props.slotRef?.(element)}
          class="flex h-full min-w-0 flex-1 items-center justify-end font-sans"
          data-testid="app-footer-page-bar"
        />
        <Show when={!props.pageBar && tokenUsage()}>
          {usage => (
            <span
              class={`font-mono font-bold ${tokenUsageColorClass()}`}
              title={usage().tooltipContent}
              aria-label={`Token usage: ${usage().percentage}% of context window used`}
              data-testid="footer-token-usage"
            >
              {usage().displayText}
            </span>
          )}
        </Show>
      </div>
    </footer>
  );
};
