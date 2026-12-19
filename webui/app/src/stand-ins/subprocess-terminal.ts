/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Interactive stand-in `TerminalSocket` speaking the exact JSON framing of
 * `WS /api/v1/sessions/{id}/subprocesses/{commandId}/terminal`, so Storybook
 * stories, Vitest component tests, and Playwright verification can type
 * directly into a live subprocess prompt and watch it echo and complete.
 */

import type { TerminalSocket } from '../components/task-details/TerminalPanel';

export function createInteractiveSubprocessSocket(
  initialScreen: string,
  onSubmitLine?: (line: string) => { output: string; exitCode?: number } | null,
): TerminalSocket {
  const messageListeners: Array<(event: { data: string }) => void> = [];
  const voidListeners: Record<'open' | 'close' | 'error', Array<() => void>> = {
    open: [],
    close: [],
    error: [],
  };
  let closed = false;
  let lineBuffer = '';
  const encodeB64 = (text: string) => {
    const bytes = new TextEncoder().encode(text);
    let bin = '';
    for (const b of bytes) bin += String.fromCharCode(b);
    return btoa(bin);
  };
  const decodeB64 = (b64: string) => {
    const bin = atob(b64);
    const bytes = Uint8Array.from(bin, ch => ch.charCodeAt(0));
    return new TextDecoder().decode(bytes);
  };
  const emitVoid = (type: 'open' | 'close' | 'error') => {
    for (const fn of voidListeners[type]) fn();
  };
  const sendFrame = (obj: Record<string, unknown>) => {
    if (closed) return;
    const payload = { data: JSON.stringify(obj) };
    for (const fn of messageListeners) fn(payload);
  };
  queueMicrotask(() => {
    if (closed) return;
    emitVoid('open');
    sendFrame({ type: 'hello', mode: 'rw' });
    sendFrame({ type: 'resize', cols: 80, rows: 12 });
    sendFrame({
      type: 'pty',
      encoding: 'base64',
      data: encodeB64(initialScreen),
      snapshot: true,
    });
  });
  const addEventListener: TerminalSocket['addEventListener'] = (
    type: 'open' | 'message' | 'close' | 'error',
    handler: ((event: { data: string }) => void) | (() => void),
  ) => {
    if (type === 'message') {
      messageListeners.push(handler as (event: { data: string }) => void);
    } else {
      voidListeners[type].push(handler as () => void);
    }
  };
  return {
    addEventListener,
    send(raw: string) {
      if (closed) return;
      try {
        const frame = JSON.parse(raw) as { type?: string; data?: string };
        if (frame.type !== 'input' || typeof frame.data !== 'string') return;
        const text = decodeB64(frame.data);
        for (const ch of text) {
          if (ch === '\x03') {
            sendFrame({ type: 'pty', encoding: 'base64', data: encodeB64('^C\r\n') });
            sendFrame({ type: 'exit', code: 130 });
            return;
          }
          if (ch === '\r' || ch === '\n') {
            sendFrame({ type: 'pty', encoding: 'base64', data: encodeB64('\r\n') });
            const submitted = lineBuffer.trim();
            lineBuffer = '';
            const reply = onSubmitLine?.(submitted);
            if (reply) {
              sendFrame({ type: 'pty', encoding: 'base64', data: encodeB64(reply.output) });
              if (reply.exitCode !== undefined) {
                sendFrame({ type: 'exit', code: reply.exitCode });
              }
            }
          } else if (ch === '\x7f' || ch === '\b') {
            if (lineBuffer.length > 0) {
              lineBuffer = lineBuffer.slice(0, -1);
              sendFrame({ type: 'pty', encoding: 'base64', data: encodeB64('\b \b') });
            }
          } else {
            lineBuffer += ch;
            sendFrame({ type: 'pty', encoding: 'base64', data: encodeB64(ch) });
          }
        }
      } catch {
        // ignore malformed frames in stand-in
      }
    },
    close() {
      if (closed) return;
      closed = true;
      emitVoid('close');
    },
  };
}
