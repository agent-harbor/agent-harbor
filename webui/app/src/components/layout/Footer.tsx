/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Footer — Keyboard shortcuts bar matching agent-harbor.com style.
 *
 * Design matches the footer from the TaskManager demo:
 * - Compact text-[9px] monospace font
 * - Simple inline layout with bold key names
 * - Terminal-style dark background
 */
import { Show, createMemo, createSignal, onCleanup, onMount } from 'solid-js';

import { useDrafts } from '../../contexts/DraftContext';
import { useFocus } from '../../contexts/FocusContext';

export const Footer = () => {
  const { createDraft } = useDrafts();
  const { focusState } = useFocus();
  const [isMac, setIsMac] = createSignal(false);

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
      repo: { mode: 'git', url: '', branch: 'main' },
      agents: [],
      runtime: { type: 'devcontainer' },
      delivery: { mode: 'pr' },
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

  return (
    <footer
      class={`
        flex items-center justify-between border-t border-gray-800 bg-[#0d1117]
        px-4 py-2 font-mono text-[9px] text-gray-600
      `}
      role="contentinfo"
      aria-label="Keyboard shortcuts"
    >
      {/* Left side - New task button */}
      <div role="toolbar" aria-label="Actions">
        <button
          onClick={() => void handleNewDraft()}
          class={`
            cursor-pointer text-gray-400 transition-colors
            hover:text-brand
            focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
          `}
          aria-label={`New draft task (${modKey()}+N)`}
        >
          <span class="text-gray-400 font-bold">{modKey()}+N</span> <span>New task</span>
        </button>
      </div>

      {/* Right side - Context-sensitive shortcuts */}
      <div class="flex gap-4" role="toolbar" aria-label="Keyboard shortcuts">
        <Show when={footerContext() === 'task-feed'}>
          <span aria-label="Keyboard shortcut: Navigate between tasks">
            <span class="text-gray-400 font-bold">↑↓</span> Navigate
          </span>
          <span aria-label={`Keyboard shortcut: Enter ${enterShortcutLabel()}`}>
            <span class="text-gray-400 font-bold">Enter</span> {enterShortcutLabel()}
          </span>
        </Show>

        <Show when={footerContext() === 'draft-task'}>
          <span aria-label={`Keyboard shortcut: Enter ${enterShortcutLabel()}`}>
            <span class="text-gray-400 font-bold">Enter</span> {enterShortcutLabel()}
          </span>
          <span aria-label="Keyboard shortcut: Shift+Enter inserts a new line">
            <span class="text-gray-400 font-bold">Shift+Enter</span> Insert newline
          </span>
          <span aria-label="Keyboard shortcut: Tab moves to the next field">
            <span class="text-gray-400 font-bold">Tab</span> Next field
          </span>
        </Show>

        <Show when={footerContext() === 'default'}>
          <span aria-label="Keyboard shortcut: Navigate between tasks">
            <span class="text-gray-400 font-bold">↑↓</span> Navigate
          </span>
          <span aria-label={`Keyboard shortcut: Enter ${enterShortcutLabel()}`}>
            <span class="text-gray-400 font-bold">Enter</span> {enterShortcutLabel()}
          </span>
          <span aria-label="Keyboard shortcut: Ctrl+? for help">
            <span class="text-gray-400 font-bold">{modKey()}+?</span> Shortcut help
          </span>
        </Show>
      </div>
    </footer>
  );
};
