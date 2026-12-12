/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Remote-View Panel Component
 *
 * Renders a live, interactive view of a headless desktop session via an
 * embedded noVNC web client. When a remote-view session is active and a viewer
 * URL is available, the panel loads that URL in an `<iframe>` the user can see
 * and drive (for example to complete an interactive login such as
 * chatgpt.com). Otherwise it shows a clear placeholder explaining how to start
 * a session.
 *
 * **Architecture Pattern**: Pure view component following MVVM. All derived
 * state (active?, label, color, viewer summary) lives in the ViewModel
 * (remote-view-vm.ts). The component only handles rendering and maps semantic
 * colors to Tailwind classes.
 *
 * **Design Guidelines**:
 * - Accent: brand-primary
 * - Dark surface backgrounds
 * - Status colors: green (connected), amber (starting), gray (inactive)
 */

import { createMemo, Show, type JSX } from 'solid-js';

import type { RemoteViewStatusResponse } from '@agent-harbor/rest-client';
import {
  getRemoteViewStatusColor,
  getRemoteViewStatusLabel,
  getRemoteViewViewerSummary,
  isRemoteViewActive,
  type RemoteViewStatusColor,
} from '../../viewmodel/remote-view-vm.js';
import { format, t } from '../../l10n';

/** The command that starts a remote-view session (code: never translated). */
const START_COMMAND = 'ah desktop login-session';

/**
 * "Start one with <command>", split around the command so the view can set it
 * in code font: the text before it and the text after it.
 */
function startHint(): [string, string] {
  const command = START_COMMAND;
  const text = format(
    t({
      comment: 'command: the CLI command that starts a session, shown in code font',
    })`Start one with ${command}`,
  );
  const at = text.indexOf(command);
  return at < 0 ? [`${text} `, ''] : [text.slice(0, at), text.slice(at + command.length)];
}

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the {@link RemoteViewPanel} component.
 */
export interface RemoteViewPanelProps {
  /**
   * Remote-view status as returned by `GET /api/v1/desktop/remote-view`.
   *
   * Explicitly allows `undefined` (rather than relying on the optional `?`)
   * so callers can bind a `createResource` accessor directly under
   * `exactOptionalPropertyTypes`.
   */
  status?: RemoteViewStatusResponse | undefined;
  /** Whether the status is still loading (no response yet). */
  loading?: boolean | undefined;
}

// =============================================================================
// Color mapping helpers (View layer responsibility)
// =============================================================================

function statusTextClass(color: RemoteViewStatusColor): string {
  switch (color) {
    case 'success':
      return 'text-status-success-text';
    case 'warning':
      return 'text-status-warning-text';
    case 'muted':
      return 'text-muted';
  }
}

function statusDotClass(color: RemoteViewStatusColor): string {
  switch (color) {
    case 'success':
      return 'bg-status-success';
    case 'warning':
      return 'bg-status-warning';
    case 'muted':
      return 'bg-status-neutral';
  }
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * Remote-View Panel.
 *
 * Shows a header with a live status indicator and viewer count, and a sized
 * body that either embeds the noVNC web client (`<iframe>`) when a session is
 * active or renders a placeholder describing how to start one.
 */
export function RemoteViewPanel(props: RemoteViewPanelProps): JSX.Element {
  const statusColor = (): RemoteViewStatusColor => getRemoteViewStatusColor(props.status);
  const statusLabel = (): string =>
    props.loading && !props.status ? format(t`Loading…`) : getRemoteViewStatusLabel(props.status);
  const active = (): boolean => isRemoteViewActive(props.status);

  // Stable embed URL. The page re-polls status every few seconds, producing a
  // fresh status object each time; without memoizing on the *value* of the URL,
  // the `<Show>` below would re-run (re-mounting the <iframe>) on every poll,
  // tearing down and reconnecting the live noVNC session and causing a visible
  // flicker. `createMemo` only notifies downstream when the string actually
  // changes (Solid's default equality is `===`), so the iframe is created once
  // and kept stable for the lifetime of a session's URL. It only re-mounts when
  // the URL genuinely changes (a new/different session) or clears (session
  // ended), which is exactly when a fresh iframe is warranted.
  const embedUrl = createMemo<string | undefined>(() =>
    active() ? (props.status?.webClientUrl ?? undefined) : undefined,
  );

  return (
    <div class="flex h-full w-full flex-col" data-testid="remote-view-panel">
      {/* Header */}
      <div class="mb-3 flex items-center justify-between px-1">
        <div class="flex items-center gap-2">
          <span class="text-sm font-medium text-primary">{format(t`Remote Desktop`)}</span>
          <div class="flex items-center gap-1.5">
            <span
              class={`h-2 w-2 rounded-full ${statusDotClass(statusColor())} ${active() ? 'animate-pulse' : ''}`}
            />
            <span
              class={`text-xs ${statusTextClass(statusColor())}`}
              data-testid="remote-view-status"
            >
              {statusLabel()}
            </span>
          </div>
        </div>
        <Show when={props.status}>
          {status => (
            <div class="flex items-center gap-2">
              <Show when={status().provider}>
                <span
                  class="rounded-full border border-bdr bg-surface-hover px-2 py-0.5 text-xs text-secondary"
                  data-testid="remote-view-provider"
                >
                  {status().provider}
                </span>
              </Show>
              <span class="text-xs text-muted" data-testid="remote-view-viewers">
                {getRemoteViewViewerSummary(status())}
              </span>
            </div>
          )}
        </Show>
      </div>

      {/* Body: embedded viewer or placeholder */}
      <div class="relative min-h-[480px] flex-1 overflow-hidden rounded-lg border border-bdr bg-surface-hover">
        <Show
          when={embedUrl()}
          keyed
          fallback={
            <div
              class="flex h-full w-full flex-col items-center justify-center gap-2 p-6 text-center"
              data-testid="remote-view-placeholder"
            >
              <span class="text-sm text-secondary">
                {props.loading && !props.status
                  ? format(t`Checking for an active remote-view session…`)
                  : format(t`No active remote-view session`)}
              </span>
              <Show when={!(props.loading && !props.status)}>
                <span class="text-xs text-muted">
                  {startHint()[0]}
                  <code
                    class="rounded border border-bdr bg-surface-page px-1.5 py-0.5 font-mono text-[11px] text-primary"
                    dir="ltr"
                  >
                    {START_COMMAND}
                  </code>
                  {startHint()[1]}
                </span>
              </Show>
            </div>
          }
        >
          {/*
            `keyed` makes this block re-render only when the URL value changes,
            so the <iframe> mounts once per session URL (no per-poll flicker).
            The callback therefore receives the resolved string directly rather
            than an accessor. The src is now a same-origin relative URL
            (`/novnc/vnc.html?...`), reverse-proxied to the local noVNC server,
            so the iframe + its VNC WebSocket pass the WebUI CSP.
          */}
          {webClientUrl => (
            <iframe
              src={webClientUrl}
              class="h-full w-full border-0"
              allow="clipboard-read; clipboard-write"
              title={format(t`Remote desktop`)}
              data-testid="remote-view-iframe"
            />
          )}
        </Show>
      </div>
    </div>
  );
}

export default RemoteViewPanel;
