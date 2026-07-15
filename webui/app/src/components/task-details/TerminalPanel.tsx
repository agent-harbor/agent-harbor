/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Live-terminal (xterm.js) panel for the Task Details center column
 * (Session-Viewer-UI-Extensions M8).
 *
 * Output reuses the session's raw PTY stream: the bidirectional
 * `GET /api/v1/sessions/{id}/terminal` WebSocket streams `PtyData`/`PtyResize`
 * frames (backlog first, then live) which are decoded and written into the
 * xterm buffer. Keystrokes typed into the terminal are forwarded back over the
 * same socket as base64 `input` frames — unless the panel is read-only
 * (observer mode or a finished/recorded session), in which case input is never
 * sent (the server also drops it defensively).
 *
 * The panel never resizes the shared agent PTY to fit the browser: it reports
 * the agent's fixed grid (cols×rows) upward via `onGrid` so the surrounding
 * column layout can adapt (see {@link ../../lib/terminal-layout}).
 */

import { onCleanup, onMount, type JSX } from 'solid-js';
import { isServer } from 'solid-js/web';

// NOTE: `@xterm/xterm` and `@xterm/addon-fit` are CommonJS packages and must
// never be evaluated during SSR (a top-level named import breaks the SSR module
// runner). They are imported dynamically inside `onMount` (client-only) below,
// so this module is SSR-safe and the route it lives in renders on the server.

export interface TerminalGridSize {
  cols: number;
  rows: number;
}

/** Minimal xterm.js Terminal surface used by this panel. */
interface TerminalInstance {
  write(data: string | Uint8Array): void;
  resize(cols: number, rows: number): void;
  onData(handler: (data: string) => void): void;
  loadAddon(addon: unknown): void;
  open(container: HTMLElement): void;
  dispose(): void;
}

/** Minimal socket surface so tests can inject a fake without a real WebSocket. */
export interface TerminalSocket {
  send(data: string): void;
  close(): void;
  addEventListener(type: 'message', handler: (event: { data: string }) => void): void;
  addEventListener(type: 'open' | 'close' | 'error', handler: () => void): void;
}

export interface TerminalPanelProps {
  sessionId: string;
  /** Absolute `ws(s)://` URL for the terminal WebSocket. */
  wsUrl: string;
  /** Read-only observer: never forward keystrokes. */
  readOnly?: boolean;
  initialCols?: number;
  initialRows?: number;
  /** Reports the agent's fixed grid so the column layout can adapt. */
  onGrid?: (grid: TerminalGridSize) => void;
  class?: string;
  /** Test seam: build the socket (defaults to a real `WebSocket`). */
  createSocket?: (url: string) => TerminalSocket;
}

const DEFAULT_COLS = 80;
const DEFAULT_ROWS = 24;

/** Decode a base64 string to raw bytes (PTY output is byte-accurate). */
function base64ToBytes(b64: string): Uint8Array {
  const binary = atob(b64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

/** Encode a UTF-8 keystroke string to base64 for the `input` frame. */
function stringToBase64(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = '';
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary);
}

export function TerminalPanel(props: TerminalPanelProps): JSX.Element {
  let container: HTMLDivElement | undefined;

  onMount(() => {
    if (isServer || container === undefined) return;

    const cols = props.initialCols ?? DEFAULT_COLS;
    const rows = props.initialRows ?? DEFAULT_ROWS;

    // Report the agent's fixed grid immediately so the column can size itself
    // before any resize frame arrives.
    props.onGrid?.({ cols, rows });

    let disposed = false;
    let cleanup = () => {};

    void (async () => {
      // Dynamic (client-only) imports keep this SSR-safe (xterm is CJS). The
      // interop handles both `{ Terminal }` (bundled ESM) and `{ default }`
      // (raw CJS namespace) shapes.
      const [xtermMod, fitMod] = await Promise.all([
        import('@xterm/xterm'),
        import('@xterm/addon-fit'),
      ]);
      // Client-only CSS side-effect (mocked out under vitest).
      await import('@xterm/xterm/css/xterm.css').catch(() => undefined);
      const host = container;
      if (disposed || host === undefined) return;

      const anyXterm = xtermMod as unknown as { Terminal?: unknown; default?: unknown };
      const TerminalCtor = (anyXterm.Terminal ??
        (anyXterm.default as { Terminal?: unknown } | undefined)?.Terminal ??
        anyXterm.default) as new (options: Record<string, unknown>) => TerminalInstance;
      const anyFit = fitMod as unknown as { FitAddon?: unknown; default?: unknown };
      const FitAddonCtor = (anyFit.FitAddon ??
        (anyFit.default as { FitAddon?: unknown } | undefined)?.FitAddon ??
        anyFit.default) as (new () => unknown) | undefined;

      const term = new TerminalCtor({
        cols,
        rows,
        convertEol: false,
        cursorBlink: !props.readOnly,
        disableStdin: props.readOnly === true,
        fontFamily:
          'ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas, "Liberation Mono", monospace',
        fontSize: 13,
        theme: { background: '#0b0f14' },
      });
      if (FitAddonCtor) {
        try {
          term.loadAddon(new FitAddonCtor());
        } catch {
          // Fit addon is best-effort; the grid is authoritative from the agent.
        }
      }
      term.open(host);

      // Forward keystrokes to the agent unless read-only.
      if (props.readOnly !== true) {
        term.onData((data: string) => {
          try {
            socket?.send(
              JSON.stringify({ type: 'input', encoding: 'base64', data: stringToBase64(data) }),
            );
          } catch {
            /* socket not ready */
          }
        });
      }

      // Connect the terminal WebSocket (skipped in envs without WebSocket unless
      // a socket factory is injected).
      let socket: TerminalSocket | null = null;
      const makeSocket = props.createSocket;
      if (makeSocket) {
        socket = makeSocket(props.wsUrl);
      } else if (typeof WebSocket !== 'undefined') {
        socket = new WebSocket(props.wsUrl) as unknown as TerminalSocket;
      }

      socket?.addEventListener('message', (event: { data: string }) => {
        let frame: Record<string, unknown>;
        try {
          frame = JSON.parse(event.data) as Record<string, unknown>;
        } catch {
          return;
        }
        switch (frame['type']) {
          case 'pty': {
            const data = frame['data'];
            if (typeof data === 'string') {
              term.write(base64ToBytes(data));
            }
            break;
          }
          case 'resize': {
            const nextCols = Number(frame['cols']);
            const nextRows = Number(frame['rows']);
            if (
              Number.isFinite(nextCols) &&
              Number.isFinite(nextRows) &&
              nextCols > 0 &&
              nextRows > 0
            ) {
              term.resize(nextCols, nextRows);
              props.onGrid?.({ cols: nextCols, rows: nextRows });
            }
            break;
          }
          case 'exit': {
            term.write('\r\n\x1b[2m[process exited]\x1b[0m\r\n');
            break;
          }
          default:
            break;
        }
      });

      cleanup = () => {
        try {
          socket?.close();
        } catch {
          /* ignore */
        }
        try {
          term.dispose();
        } catch {
          /* ignore */
        }
      };
      if (disposed) cleanup();
    })();

    onCleanup(() => {
      disposed = true;
      cleanup();
    });
  });

  return (
    <div
      ref={container}
      class={`h-full min-h-0 w-full overflow-auto bg-[#0b0f14] p-2 ${props.class ?? ''}`}
      data-testid="terminal-panel"
      data-session-id={props.sessionId}
      data-readonly={props.readOnly === true ? 'true' : 'false'}
    />
  );
}

export default TerminalPanel;
