/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Optional right-sidebar inspector opened on click from an anti-halting feed
 * row when substantial diagnostic evidence (process tree, output tail, bundle)
 * or a larger interactive subprocess terminal is requested.
 */

import { Show, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import type { FeedAntiHalting } from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';

import { SubprocessTerminalEmbed, type SubprocessTerminalActions } from './SubprocessTerminalEmbed';

export interface InspectedAntiHalting {
  sessionId: string;
  itemId: string;
  info: FeedAntiHalting;
}

export interface AntiHaltingInspectorPanelProps {
  inspected: InspectedAntiHalting;
  subprocessActions?: SubprocessTerminalActions | undefined;
  readOnly?: boolean | undefined;
  onClose: () => void;
}

export function AntiHaltingInspectorPanel(props: AntiHaltingInspectorPanelProps): JSX.Element {
  const info = () => props.inspected.info;

  return (
    <div
      class="flex flex-col gap-3 border-b border-bdr p-4"
      data-testid="anti-halting-sidebar-inspector"
      data-command-id={info().commandId}
    >
      <div class="flex items-center justify-between gap-2">
        <div class="min-w-0">
          <div class="text-xs font-semibold text-heading">{format(t`Anti-Halting Inspector`)}</div>
          <Show when={info().command}>
            <div
              class="truncate font-mono text-[11px] text-secondary"
              dir="ltr"
              title={info().command}
            >
              $ {info().command}
            </div>
          </Show>
        </div>
        <button
          type="button"
          class="rounded px-2 py-1 text-xs text-muted transition-colors hover:text-heading"
          data-testid="anti-halting-inspector-close"
          onClick={() => props.onClose()}
        >
          {format(t`Close`)}
        </button>
      </div>

      <p class="text-xs text-primary">{info().summary}</p>

      <div class="grid grid-cols-2 gap-2 rounded-md border border-bdr-subtle bg-surface-page p-2.5 text-xs">
        <div>
          <div class="text-[10px] uppercase tracking-wide text-muted">
            {format(t`Classification`)}
          </div>
          <div class="font-medium text-primary">
            {info().classification || format(t`Unknown`)}
            {info().confidencePct ? ` (${info().confidencePct}%)` : ''}
          </div>
        </div>
        <Show when={info().diagnosticLevel}>
          <div>
            <div class="text-[10px] uppercase tracking-wide text-muted">
              {format(t`Diagnostic level`)}
            </div>
            <div class="font-mono text-primary">{info().diagnosticLevel}</div>
          </div>
        </Show>
        <Show when={info().pid !== undefined || info().commandId}>
          <div class="col-span-2">
            <div class="text-[10px] uppercase tracking-wide text-muted">{format(t`Process`)}</div>
            <div class="font-mono text-[11px] text-primary">
              {[info().pid !== undefined ? `PID ${info().pid}` : '', info().commandId ?? '']
                .filter(Boolean)
                .join(' · ')}
            </div>
          </div>
        </Show>
        <Show when={info().evidence?.bundlePath}>
          <div class="col-span-2">
            <div class="text-[10px] uppercase tracking-wide text-muted">
              {format(t`Evidence bundle`)}
            </div>
            <div
              class="truncate font-mono text-[11px] text-secondary"
              title={info().evidence!.bundlePath}
            >
              {info().evidence!.bundlePath}
            </div>
          </div>
        </Show>
      </div>

      <Show when={info().ptyAttachable && info().commandId && props.subprocessActions}>
        <SubprocessTerminalEmbed
          sessionId={props.inspected.sessionId}
          commandId={info().commandId!}
          command={info().command}
          actions={props.subprocessActions!}
          readOnly={props.readOnly}
          size="sidebar"
        />
      </Show>

      <Show when={info().evidence?.blockedState}>
        <div class="flex flex-col gap-1">
          <div class="text-[11px] font-medium text-secondary">{format(t`Diagnostic evidence`)}</div>
          <pre class="max-h-36 overflow-auto whitespace-pre-wrap rounded border border-bdr-subtle bg-surface-page p-2 font-mono text-[11px] text-primary">
            {info().evidence!.blockedState}
          </pre>
        </div>
      </Show>

      <Show when={info().evidence?.processTree && info().evidence!.processTree!.length > 0}>
        <div class="flex flex-col gap-1">
          <div class="text-[11px] font-medium text-secondary">{format(t`Process tree`)}</div>
          <pre class="max-h-48 overflow-auto whitespace-pre-wrap rounded border border-bdr-subtle bg-surface-page p-2 font-mono text-[11px] text-primary">
            {info().evidence!.processTree!.join('\n')}
          </pre>
        </div>
      </Show>

      <Show
        when={
          info().evidence?.stdoutTail &&
          info().evidence!.stdoutTail!.length > 0 &&
          !info().ptyAttachable
        }
      >
        <div class="flex flex-col gap-1">
          <div class="text-[11px] font-medium text-secondary">{format(t`Recent output`)}</div>
          <pre class="max-h-48 overflow-auto whitespace-pre-wrap rounded border border-bdr-subtle bg-surface-page p-2 font-mono text-[11px] text-primary">
            {info().evidence!.stdoutTail!.join('\n')}
          </pre>
        </div>
      </Show>

      <Show when={info().feedback}>
        <div class="flex flex-col gap-1">
          <div class="text-[11px] font-medium text-secondary">
            {format(t`Feedback delivered to agent`)}
          </div>
          <pre class="max-h-40 overflow-auto whitespace-pre-wrap rounded border border-bdr-subtle bg-surface-page p-2 font-mono text-[11px] text-primary">
            {info().feedback}
          </pre>
        </div>
      </Show>
    </div>
  );
}
