/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createEffect, createSignal } from 'solid-js';

export type SaveStatusType = 'unsaved' | 'saving' | 'saved' | 'error';

type SaveStatusProps = {
  status: SaveStatusType;
  class?: string;
};

export const SaveStatus = (props: SaveStatusProps) => {
  const [currentStatus, setCurrentStatus] = createSignal<SaveStatusType>('saved');

  createEffect(() => {
    setCurrentStatus(props.status);
  });

  const getStatusConfig = (status: SaveStatusType) => {
    switch (status) {
      case 'unsaved':
        return {
          text: 'Unsaved',
          icon: '○',
          color: 'text-muted',
          bgColor: 'bg-surface-overlay border border-default',
        };
      case 'saving':
        return {
          text: 'Saving...',
          icon: '⟳',
          color: 'text-status-warning',
          bgColor: 'bg-surface-overlay border border-status-warning/30',
        };
      case 'saved':
        return {
          text: 'Saved',
          icon: '✓',
          color: 'text-status-success',
          bgColor: 'bg-surface-overlay border border-status-success/30',
        };
      case 'error':
        return {
          text: 'Save failed',
          icon: '✗',
          color: 'text-status-error',
          bgColor: 'bg-surface-overlay border border-status-error/30',
        };
    }
  };

  const config = () => getStatusConfig(currentStatus());

  return (
    <div
      role="status"
      class={`
        inline-flex items-center gap-1 rounded-md px-2 py-1 text-xs font-medium
        transition-colors
        ${config().color}
        ${config().bgColor}
        ${props.class || ''}
      `}
      aria-live="polite"
      aria-atomic="true"
      aria-label={`Save status: ${config().text}`}
    >
      <span class="text-sm" aria-hidden="true">
        {config().icon}
      </span>
      <span>{config().text}</span>
    </div>
  );
};
