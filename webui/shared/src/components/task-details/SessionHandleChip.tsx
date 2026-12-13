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

import { format, t } from '../../l10n';
import type { SessionHandleDisplay } from '../../lib/session-handle.js';

/** A copy button's feedback after the copy succeeded (this chip, the progress popup's branch). */
export const copiedLabel = () => format(t`Copied`);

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
  const supersededTitle = () => {
    const handle = props.handle.text;
    return format(
      t({
        comment: 'handle: a session handle (an identifier)',
      })`${handle} (this session no longer holds this handle)`,
    );
  };
  const copyLabel = () => {
    const handle = props.handle.text;
    return format(
      t({ comment: 'handle: a session handle (an identifier)' })`Copy handle ${handle}`,
    );
  };
  return (
    <span class="inline-flex flex-shrink-0 items-center gap-1 rounded border border-bdr-subtle bg-surface-hover px-2 py-1 text-xs">
      <span
        class={`whitespace-nowrap font-mono text-primary ${
          props.handle.superseded ? 'line-through opacity-70' : ''
        }`}
        title={props.handle.superseded ? supersededTitle() : props.handle.text}
        dir="ltr"
        data-testid="task-details-handle"
        data-superseded={props.handle.superseded ? 'true' : 'false'}
      >
        {props.handle.text}
      </span>
      <button
        type="button"
        class="rounded px-1 text-muted hover:text-primary"
        aria-label={copyLabel()}
        title={format(t`Copy handle`)}
        onClick={copy}
      >
        {copied() ? copiedLabel() : format(t({ ctx: 'verb' })`Copy`)}
      </button>
    </span>
  );
}
