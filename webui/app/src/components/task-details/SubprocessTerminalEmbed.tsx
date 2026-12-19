/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Embedded interactive subprocess terminal backed by the real `<TerminalPanel>`
 * and the passthrough recorder's `/api/v1/sessions/{id}/subprocesses/{cmd}/terminal`
 * WebSocket bridge.
 */

import { Show, createSignal, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { TerminalPanel, type TerminalSocket } from './TerminalPanel';

export interface SubprocessTerminalActions {
  /** Builds the `ws(s)://` URL for the subprocess terminal WebSocket. */
  wsUrl: (sessionId: string, commandId: string, opts?: { observer?: boolean }) => string;
  /** Optional socket seam for Storybook / tests (defaults to browser WebSocket). */
  createSocket?: (url: string) => TerminalSocket;
  /** Sends Ctrl+C (`0x03`) to the subprocess. */
  interrupt?: (sessionId: string, commandId: string) => Promise<void>;
  /** Hands the subprocess back to the agent. */
  handBack?: (sessionId: string, commandId: string) => Promise<void>;
  /** Terminates the subprocess tree. */
  kill?: (sessionId: string, commandId: string) => Promise<void>;
}

export interface SubprocessTerminalEmbedProps {
  sessionId: string;
  commandId: string;
  command?: string | undefined;
  actions: SubprocessTerminalActions;
  readOnly?: boolean | undefined;
  /** Taller viewport when shown in the right sidebar inspector. */
  size?: 'inline' | 'sidebar' | undefined;
}

export function SubprocessTerminalEmbed(props: SubprocessTerminalEmbedProps): JSX.Element {
  const [busy, setBusy] = createSignal(false);
  const [actionError, setActionError] = createSignal<string | null>(null);
  const [statusNote, setStatusNote] = createSignal<string | null>(null);

  const runAction = async (
    fn: ((sessionId: string, commandId: string) => Promise<void>) | undefined,
    doneNote: string,
  ) => {
    if (!fn || busy()) return;
    setBusy(true);
    setActionError(null);
    try {
      await fn(props.sessionId, props.commandId);
      setStatusNote(doneNote);
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  const wsUrl = () =>
    props.actions.wsUrl(
      props.sessionId,
      props.commandId,
      props.readOnly ? { observer: true } : undefined,
    );

  return (
    <div
      class="flex flex-col gap-2"
      data-testid="subprocess-terminal-embed"
      data-command-id={props.commandId}
    >
      <div
        class={`overflow-hidden rounded-lg ${props.size === 'sidebar' ? 'h-80' : 'h-60'}`}
        data-testid="subprocess-terminal-viewport"
      >
        <TerminalPanel
          sessionId={props.sessionId}
          wsUrl={wsUrl()}
          readOnly={props.readOnly ?? false}
          initialCols={80}
          initialRows={props.size === 'sidebar' ? 18 : 12}
          autoFocus={false}
          {...(props.actions.createSocket ? { createSocket: props.actions.createSocket } : {})}
          class="h-full"
        />
      </div>
      <Show when={!props.readOnly}>
        <div class="flex flex-wrap items-center gap-2">
          <Show when={props.actions.interrupt}>
            <button
              type="button"
              class="btn btn-secondary btn-sm focus-ring"
              disabled={busy()}
              data-testid="subprocess-terminal-ctrl-c"
              onClick={() =>
                void runAction(props.actions.interrupt, format(t`Sent Ctrl+C to subprocess.`))
              }
            >
              {format(
                t({ comment: 'Ctrl+C is a key combination and stays as it is' })`Send Ctrl+C`,
              )}
            </button>
          </Show>
          <Show when={props.actions.handBack}>
            <button
              type="button"
              class="btn btn-secondary btn-sm focus-ring"
              disabled={busy()}
              data-testid="subprocess-terminal-hand-back"
              onClick={() =>
                void runAction(props.actions.handBack, format(t`Handed subprocess back to agent.`))
              }
            >
              {format(t`Hand back to agent`)}
            </button>
          </Show>
          <Show when={props.actions.kill}>
            <button
              type="button"
              class="btn btn-secondary btn-sm border-status-error/40 text-status-error-text focus-ring"
              disabled={busy()}
              data-testid="subprocess-terminal-kill"
              onClick={() => void runAction(props.actions.kill, format(t`Terminated subprocess.`))}
            >
              {format(t({ ctx: 'kill a command' })`Kill`)}
            </button>
          </Show>
          <Show when={statusNote()}>
            {note => (
              <span class="text-xs text-secondary" data-testid="subprocess-terminal-status">
                {note()}
              </span>
            )}
          </Show>
          <Show when={actionError()}>
            {err => (
              <span
                class="text-xs text-status-error-text"
                role="alert"
                data-testid="subprocess-terminal-error"
              >
                {err()}
              </span>
            )}
          </Show>
        </div>
      </Show>
    </div>
  );
}
