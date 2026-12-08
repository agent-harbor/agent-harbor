/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The one comment composer for a comment to the Manager: the changes
 * sidebar's range popover and AREQ cards, and the feature catalog's comments.
 */

import { Show, type JSX } from 'solid-js';

import { ComposerTextarea } from './ComposerTextarea.js';

export interface CommentComposerProps {
  /** The selected text, or null for a comment on the whole item. */
  quote: string | null;
  /** What a null quote is about, e.g. "the whole AREQ". */
  whole?: string;
  /** The quote is code (a diff selection): set in mono, as the selected text. */
  code?: boolean;
  /** Where the comment goes, e.g. "in the conversation it came from". */
  destination?: string | undefined;
  value: string;
  onInput: (value: string) => void;
  sending: boolean;
  sent: boolean;
  error?: string | undefined;
  onCancel: () => void;
  onSend: () => void;
  testId: (part: 'input' | 'send' | 'sent') => string;
  /** The send button's label (default "Send"; "Add" where comments are staged). */
  sendLabel?: string;
}

/**
 * The one comment composer (RSB-22/23): the range popover's and the AREQ
 * card's docked one. The quote in a left-ruled block (<= 3 lines), the
 * comment's field (one line, it wraps and grows upwards: ds-composer-grow),
 * the destination on its own line (it wraps, never truncated), then
 * Cancel and Send; "Sent to the Manager." in the success tone once sent.
 * Escape cancels, Ctrl/⌘+Enter sends.
 */
export function CommentComposer(props: CommentComposerProps): JSX.Element {
  return (
    <>
      <blockquote
        class="mb-2 line-clamp-3 border-l-2 border-bdr pl-2 text-secondary"
        classList={{ 'font-mono whitespace-pre-wrap': !!props.quote && !!props.code }}
      >
        {props.quote ?? (
          <span class="italic text-muted">Regarding {props.whole ?? 'all of it'}</span>
        )}
      </blockquote>
      <Show
        when={!props.sent}
        fallback={
          <p
            class="py-2 text-[color-mix(in_oklab,var(--status-success)_62%,var(--text-primary))]"
            data-testid={props.testId('sent')}
          >
            Sent to the Manager.
          </p>
        }
      >
        <ComposerTextarea
          ref={el => setTimeout(() => el.focus(), 0)}
          class="block w-full rounded border border-bdr-interactive bg-surface-input p-1.5 text-xs text-heading focus:border-brand focus:outline-none"
          placeholder="Your comment for the Manager…"
          aria-label="Comment for the Manager"
          value={props.value}
          data-testid={props.testId('input')}
          onInput={e => props.onInput(e.currentTarget.value)}
          onKeyDown={e => {
            if (e.key === 'Escape') {
              e.preventDefault();
              props.onCancel();
            } else if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
              e.preventDefault();
              props.onSend();
            }
          }}
        />
        <Show when={props.error}>
          {message => <p class="mt-1 text-status-error-text">{message()}</p>}
        </Show>
        <p class="mt-1 text-[11px] text-muted">
          To the Manager{props.destination ? `, ${props.destination}` : ''}
        </p>
        <div class="mt-2 flex items-center justify-end gap-2">
          <button
            type="button"
            class="btn btn-secondary btn-sm h-7"
            onClick={() => props.onCancel()}
          >
            Cancel
          </button>
          <button
            type="button"
            class="btn btn-primary btn-sm h-7"
            disabled={props.sending || props.value.trim() === ''}
            data-testid={props.testId('send')}
            onClick={() => props.onSend()}
          >
            {props.sending ? 'Sending…' : (props.sendLabel ?? 'Send')}
          </button>
        </div>
      </Show>
    </>
  );
}
