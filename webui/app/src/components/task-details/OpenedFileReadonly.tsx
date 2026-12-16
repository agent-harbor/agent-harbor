/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * OpenedFileReadonly -- the read-only file view shown in the Task Details files
 * sidebar when a click-to-open link resolves to an unmodified file
 * (see `specs/Clickable-Identifiers.md`, § "WebUI (Task Details page)").
 */

import { Show, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { OpenedReadonlyFile } from '../../lib/file-link-opener';

export interface OpenedFileReadonlyProps {
  opened: OpenedReadonlyFile;
  onClose: () => void;
}

export function OpenedFileReadonly(props: OpenedFileReadonlyProps): JSX.Element {
  const opened = () => props.opened;
  return (
    <div
      class="border-b border-bdr p-4"
      data-testid="opened-file-readonly"
      data-file-path={opened().path}
    >
      <div class="mb-2 flex items-center justify-between gap-2">
        <span
          class="truncate font-mono text-sm font-semibold text-heading"
          title={opened().path}
          dir="ltr"
          data-testid="opened-file-readonly-path"
        >
          {opened().path}
          {opened().line !== undefined ? `:${opened().line}` : ''}
        </span>
        <div class="flex items-center gap-2">
          <span class="chip chip-neutral">{format(t`read-only`)}</span>
          <button
            type="button"
            class="rounded px-2 py-1 text-xs text-muted transition-colors hover:text-heading"
            data-testid="opened-file-readonly-close"
            onClick={() => props.onClose()}
          >
            {format(t`Close`)}
          </button>
        </div>
      </div>
      <Show when={opened().state.loading}>
        <div class="text-xs text-muted" data-testid="opened-file-readonly-loading">
          {format(t`Loading file…`)}
        </div>
      </Show>
      <Show when={opened().state.error}>
        <div class="text-xs text-status-error" data-testid="opened-file-readonly-error">
          {opened().state.error}
        </div>
      </Show>
      <Show when={opened().state.metadata?.binary}>
        <div class="text-xs text-muted">{format(t`Binary file: preview unavailable.`)}</div>
      </Show>
      <Show when={opened().state.text !== undefined}>
        <pre
          class="max-h-64 overflow-auto whitespace-pre-wrap rounded bg-surface-page p-2 font-mono text-xs text-heading"
          dir="ltr"
          data-testid="opened-file-readonly-content"
        >
          {opened().state.text}
        </pre>
      </Show>
    </div>
  );
}

export default OpenedFileReadonly;
