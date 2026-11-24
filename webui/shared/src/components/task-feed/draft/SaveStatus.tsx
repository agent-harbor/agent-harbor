/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createEffect, createSignal, Show } from 'solid-js';

export type SaveStatusType = 'unsaved' | 'saving' | 'saved' | 'error';

type SaveStatusProps = {
  status: SaveStatusType;
  /** Offered while the save failed: "Retry" (CARD-38). */
  onRetry?: () => void;
  class?: string;
};

/**
 * The draft's save status (CARD-38): a glyph in the status hue and a word,
 * 12 px sans, plain text with no frame in both themes (a frame read as a
 * button); the word is the secondary text (the light theme's warning and
 * success hues are below 4.5:1 as text), the error text colour only when the
 * save failed, with a Retry link button then (when the caller can retry).
 * Used by the draft card and the instructions card alike.
 */
export const SaveStatus = (props: SaveStatusProps) => {
  const [currentStatus, setCurrentStatus] = createSignal<SaveStatusType>('saved');

  createEffect(() => {
    setCurrentStatus(props.status);
  });

  const getStatusConfig = (status: SaveStatusType) => {
    switch (status) {
      case 'unsaved':
        return { text: 'Unsaved', icon: '○', glyph: 'text-muted', word: 'text-secondary' };
      case 'saving':
        return { text: 'Saving…', icon: '⟳', glyph: 'text-status-warning', word: 'text-secondary' };
      case 'saved':
        return { text: 'Saved', icon: '✓', glyph: 'text-status-success', word: 'text-secondary' };
      case 'error':
        return {
          text: 'Save failed',
          icon: '✗',
          glyph: 'text-status-error-text',
          word: 'text-status-error-text',
        };
    }
  };

  const config = () => getStatusConfig(currentStatus());

  return (
    <div
      role="status"
      class={`inline-flex h-6 flex-none items-center gap-1 whitespace-nowrap px-1 font-manrope text-xs font-medium ${props.class || ''}`}
      aria-live="polite"
      aria-atomic="true"
      aria-label={`Save status: ${config().text}`}
      data-save-status={currentStatus()}
    >
      <span class={config().glyph} aria-hidden="true">
        {config().icon}
      </span>
      <span class={config().word}>{config().text}</span>
      <Show when={currentStatus() === 'error' && props.onRetry}>
        <button
          type="button"
          class="ml-1 rounded px-0.5 font-semibold text-brand-primary underline underline-offset-2 hover:text-heading focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60"
          onClick={() => props.onRetry?.()}
          data-testid="save-status-retry"
        >
          Retry
        </button>
      </Show>
    </div>
  );
};
