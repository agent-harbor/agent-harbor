/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The session's handle on the task page's header (WSID-AREQ1 in
 * specs/WebUI-PRD.md; SH-AREQ6 in specs/Session-Handles.md): a monospace chip
 * with the handle exactly as the server sent it, never truncated in the middle,
 * and a button that copies it. A handle the session no longer holds is drawn
 * struck through with a title that says so.
 */

import { createSignal, type JSX } from 'solid-js';

import type { SessionHandleDisplay } from '../../lib/session-handle.js';

export interface SessionHandleChipProps {
  handle: SessionHandleDisplay;
}

async function writeClipboard(text: string): Promise<void> {
  if (typeof navigator !== 'undefined' && navigator.clipboard) {
    await navigator.clipboard.writeText(text);
    return;
  }
  throw new Error('Clipboard API is not available.');
}

export function SessionHandleChip(props: SessionHandleChipProps): JSX.Element {
  const [copied, setCopied] = createSignal(false);
  const copy = async () => {
    try {
      await writeClipboard(props.handle.text);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      // The text stays selectable in the chip; nothing else to do.
    }
  };
  return (
    <span class="inline-flex flex-shrink-0 items-center gap-1 rounded border border-bdr-subtle bg-surface-hover px-2 py-1 text-xs">
      <span
        class={`whitespace-nowrap font-mono text-primary ${
          props.handle.superseded ? 'line-through opacity-70' : ''
        }`}
        title={
          props.handle.superseded
            ? `${props.handle.text} (this session no longer holds this handle)`
            : props.handle.text
        }
        data-testid="task-details-handle"
        data-superseded={props.handle.superseded ? 'true' : 'false'}
      >
        {props.handle.text}
      </span>
      <button
        type="button"
        class="rounded px-1 text-muted hover:text-primary"
        aria-label={`Copy handle ${props.handle.text}`}
        title="Copy handle"
        onClick={copy}
      >
        {copied() ? 'Copied' : 'Copy'}
      </button>
    </span>
  );
}
