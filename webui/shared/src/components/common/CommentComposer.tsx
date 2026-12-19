/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The one comment composer for a comment to the Manager: the changes
 * sidebar's range popover and AREQ cards, and the feature catalog's comments.
 */

import { Show, type JSX } from 'solid-js';

import { format, t } from '../../l10n';
import { ComposerTextarea } from './ComposerTextarea.js';

/**
 * Where a comment to the Manager goes. A kind, not a phrase, so each line that
 * names it is one whole sentence a translator sees (specs/Localization.md
 * § Message format and message IDs: sentences are never spliced from fragments).
 */
export type CommentDestination =
  /** The conversation the page is in. */
  | 'this-conversation'
  /** A new Manager conversation. */
  | 'new-conversation'
  /** The conversation the item (an AREQ) came from. */
  | 'origin-conversation'
  /** Staged, then sent as one turn with the other comments (the feature catalog). */
  | 'staged';

/** The composer's line naming where the comment goes. */
export function commentDestinationLine(destination: CommentDestination | undefined): string {
  switch (destination) {
    case 'this-conversation':
      return format(t`To the Manager, in this conversation`);
    case 'new-conversation':
      return format(t`To the Manager, in a new conversation`);
    case 'origin-conversation':
      return format(t`To the Manager, in the conversation it came from`);
    case 'staged':
      return format(t`To the Manager, sent with your other comments`);
    default:
      return format(t`To the Manager`);
  }
}

export interface CommentComposerProps {
  /** The selected text, or null for a comment on the whole item. */
  quote: string | null;
  /**
   * The line shown for a null quote, a whole sentence ("Regarding the whole
   * AREQ"); default "Regarding all of it".
   */
  regarding?: string;
  /** The quote is code (a diff selection): set in mono, as the selected text. */
  code?: boolean;
  /** Where the comment goes; absent: the Manager, with no more said. */
  destination?: CommentDestination | undefined;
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

/** The send button's default label. */
const sendLabel = () => format(t({ ctx: 'send a comment' })`Send`);

/**
 * The one comment composer (RSB-22/23): the range popover's and the AREQ
 * card's docked one. The quote in a left ruled block (<= 3 lines), the
 * comment's field (one line, it wraps and grows upwards: ds-composer-grow),
 * the destination on its own line (it wraps, never truncated), then
 * Cancel and Send; "Sent to the Manager." in the success tone once sent.
 * Escape cancels, Ctrl/⌘+Enter sends.
 */
export function CommentComposer(props: CommentComposerProps): JSX.Element {
  return (
    <>
      <blockquote
        class="mb-2 line-clamp-3 border-s-2 border-bdr ps-2 text-secondary"
        classList={{ 'font-mono whitespace-pre-wrap': !!props.quote && !!props.code }}
        // Code reads left to right; a prose quote by its own script.
        dir={props.quote && props.code ? 'ltr' : 'auto'}
      >
        {props.quote ?? (
          <span class="italic text-muted">{props.regarding ?? format(t`Regarding all of it`)}</span>
        )}
      </blockquote>
      <Show
        when={!props.sent}
        fallback={
          <p
            class="py-2 text-[color-mix(in_oklab,var(--status-success)_62%,var(--text-primary))]"
            data-testid={props.testId('sent')}
          >
            {format(t`Sent to the Manager.`)}
          </p>
        }
      >
        <ComposerTextarea
          ref={el => setTimeout(() => el.focus(), 0)}
          class="block w-full rounded border border-bdr-interactive bg-surface-input p-1.5 text-xs text-heading focus:border-brand focus:outline-none"
          placeholder={format(t`Your comment for the Manager…`)}
          aria-label={format(t`Comment for the Manager`)}
          dir="auto"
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
          {message => (
            <p class="mt-1 text-status-error-text" dir="auto">
              {message()}
            </p>
          )}
        </Show>
        <p class="mt-1 text-[11px] text-muted">{commentDestinationLine(props.destination)}</p>
        <div class="mt-2 flex items-center justify-end gap-2">
          <button
            type="button"
            class="btn btn-secondary btn-sm h-7"
            onClick={() => props.onCancel()}
          >
            {format(t`Cancel`)}
          </button>
          <button
            type="button"
            class="btn btn-primary btn-sm h-7"
            disabled={props.sending || props.value.trim() === ''}
            data-testid={props.testId('send')}
            onClick={() => props.onSend()}
          >
            {props.sending ? format(t`Sending…`) : (props.sendLabel ?? sendLabel())}
          </button>
        </div>
      </Show>
    </>
  );
}
