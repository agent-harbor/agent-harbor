/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One AREQ as a compact card (RS-AREQ9): its title, a clamped excerpt of its
 * text soft-wrapped to the card's width (the spec file's hard line breaks are
 * undone), the repository and spec file, its stage and origin. A click on the
 * excerpt expands it.
 *
 * A proposed AREQ is edited in place: a click on its title or its expanded
 * text turns it into an editor; Enter or leaving the field saves through the
 * reword route (`PATCH /api/v1/areqs/{key}`), Escape cancels. Leaving the
 * window does not save, nor does moving to the card's own buttons: Approve and
 * Reject are one click each, and while editing they drop the unsaved edit.
 * Selecting a range of the title or text offers a comment sent to the Manager
 * in the conversation the AREQ came from (only with `onComment`). The footer's
 * Comment button (the operator's, in place of the "conversation" link) does
 * the same for whatever text is selected, `Regarding "<quote>": <comment>`,
 * and with nothing selected comments on the whole AREQ.
 */

import { For, Show, createSignal, type JSX } from 'solid-js';

import type { Areq, ChangesApi } from './changes-api';
import {
  ageInStage,
  areqCommentText,
  reflowParagraphs,
  reflowText,
  stageLabel,
} from './changes-vm';
import { SelectionComment, type SelectedRange } from './SelectionComment';
import { SESSION_CARD_SURFACE } from '../task-feed/session/SessionCardView';

export type AreqField = 'title' | 'text';

export interface AreqCardProps {
  areq: Areq;
  /** Needed for a proposed AREQ's approve, reject and reword. */
  api?: ChangesApi;
  /** Re-reads the ledger after an action. */
  onChanged?: () => Promise<void>;
  /** Sends a range comment to the Manager; without it no comment is offered. */
  onComment?: (areq: Areq, selection: SelectedRange<AreqField>, comment: string) => Promise<void>;
  /**
   * Sends the Comment button's text to the Manager, in the conversation the
   * AREQ came from; without it the card has no Comment button.
   */
  onSendComment?: (areq: Areq, text: string) => Promise<void>;
  /** The Comment button's initial state (Storybook, tests). */
  initialCommentDraft?: { quote: string | null; comment?: string };
  onOpenSession?: ((sessionId: string) => void) | undefined;
  /** Story and test states. */
  initialExpanded?: boolean;
  initialEditing?: AreqField;
  initialComment?: SelectedRange<AreqField> & { comment?: string };
}

// The shared buttons (RSB-70/73): Approve the one primary action, Reject a
// bordered secondary that turns to the error tone on hover, Comment and
// more/less quiet ghosts — 28 px tall.
const BTN = 'btn btn-secondary btn-sm h-7 hover:text-status-error-text';
const BTN_PRIMARY = 'btn btn-primary btn-sm h-7';
const BTN_GHOST = 'btn btn-ghost btn-sm h-7';

/** An editor's height follows its text (the 2 px are its borders). */
function growToFit(el: HTMLTextAreaElement): void {
  el.style.height = 'auto';
  el.style.height = `${el.scrollHeight + 2}px`;
}

/** The stage's tone of the shared `.chip` (RSB-18/68). */
const STAGE_CHIP: Partial<Record<Areq['stage'], string>> = {
  proposed: 'chip-brand',
  approved: 'chip-success',
  rejected: 'chip-error',
};

/** A click that ended a drag-selection is a selection, not a click. */
function selecting(): boolean {
  const selection = typeof window !== 'undefined' ? window.getSelection() : null;
  return !!selection && !selection.isCollapsed && selection.toString().trim() !== '';
}

export function AreqCard(props: AreqCardProps): JSX.Element {
  const a = () => props.areq;
  const key = () => a().key;
  const proposed = () => a().stage === 'proposed' && !!props.api;
  const [expanded, setExpanded] = createSignal(props.initialExpanded ?? false);
  const [editing, setEditing] = createSignal<AreqField | undefined>(
    props.initialEditing && props.areq.stage === 'proposed' ? props.initialEditing : undefined,
  );
  const [busy, setBusy] = createSignal(false);
  const [failure, setFailure] = createSignal<string | undefined>();
  // The Comment button's composer: the quote it took (null: the whole AREQ).
  const [draft, setDraft] = createSignal<{ quote: string | null } | undefined>(
    props.initialCommentDraft ? { quote: props.initialCommentDraft.quote } : undefined,
  );
  const [draftText, setDraftText] = createSignal(props.initialCommentDraft?.comment ?? '');
  const [draftState, setDraftState] = createSignal<'idle' | 'sending' | 'sent'>('idle');
  const [draftError, setDraftError] = createSignal<string | undefined>();
  const openComment = () => {
    const selection = typeof window !== 'undefined' ? window.getSelection() : null;
    const quote = selection && !selection.isCollapsed ? selection.toString().trim() : '';
    setDraft({ quote: quote || null });
    setDraftText('');
    setDraftState('idle');
    setDraftError(undefined);
  };
  const sendComment = async () => {
    const send = props.onSendComment;
    const d = draft();
    if (!send || !d || draftText().trim() === '') return;
    setDraftState('sending');
    setDraftError(undefined);
    try {
      await send(a(), areqCommentText({ areq: a(), quote: d.quote, comment: draftText() }));
      setDraftState('sent');
      setTimeout(() => setDraft(undefined), 1200);
    } catch (e) {
      setDraftState('idle');
      setDraftError(e instanceof Error ? e.message : String(e));
    }
  };
  const paragraphs = () => reflowParagraphs(a().text);
  const excerpt = () => paragraphs().join(' ');
  /** Whether three lines may clamp it (a heuristic: the card's width is not known here). */
  const long = () => paragraphs().length > 1 || excerpt().length > 150;

  /** Runs an action, then re-reads the ledger; true when both succeeded. */
  async function run(action: () => Promise<unknown>): Promise<boolean> {
    setBusy(true);
    setFailure(undefined);
    try {
      await action();
      await props.onChanged?.();
      return true;
    } catch (e) {
      setFailure(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setBusy(false);
    }
  }

  // Leaving the field saves too, so the Enter that saved must not save a second time on blur.
  let settled = false;
  function startEditing(field: AreqField): void {
    if (!proposed() || selecting()) return;
    settled = false;
    setFailure(undefined);
    setEditing(field);
  }

  async function save(field: AreqField, value: string): Promise<void> {
    if (settled) return;
    settled = true;
    const next = value.trim();
    const current = field === 'title' ? a().title.trim() : reflowText(a().text);
    if (next === '' || next === current) {
      setEditing(undefined);
      return;
    }
    const api = props.api;
    if (!api) return;
    const ok = await run(() => api.rewordAreq(key(), { [field]: next }));
    if (ok) setEditing(undefined);
    else settled = false;
  }

  function cancel(): void {
    settled = true;
    setEditing(undefined);
  }

  // The card's buttons: focus moving there (an Approve click) is not "leaving the field".
  let actions: HTMLElement | undefined;
  const blurSave =
    (field: AreqField) =>
    (e: FocusEvent & { currentTarget: HTMLInputElement | HTMLTextAreaElement }) => {
      // The window lost focus (another app, a devtools click): the field keeps it on return.
      if (typeof document !== 'undefined' && !document.hasFocus()) return;
      const next = e.relatedTarget;
      if (next instanceof Node && actions?.contains(next)) return;
      void save(field, e.currentTarget.value);
    };

  /** Approve or reject; an edit in progress is dropped, as Escape would. */
  function act(action: (api: ChangesApi) => Promise<unknown>): void {
    const api = props.api;
    if (!api) return;
    if (editing()) cancel();
    void run(() => action(api));
  }

  const editKeys = (field: AreqField) => (e: KeyboardEvent & { currentTarget: HTMLElement }) => {
    const target = e.currentTarget as HTMLInputElement | HTMLTextAreaElement;
    // An IME composition's Enter commits the composition, not the edit.
    if (e.isComposing) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      cancel();
    } else if (e.key === 'Enter' && (!e.shiftKey || field === 'title')) {
      // A title is one line: Shift+Enter saves it too.
      e.preventDefault();
      void save(field, target.value);
    }
  };

  const describe = (range: Range): AreqField | null => {
    const el =
      range.commonAncestorContainer instanceof Element
        ? range.commonAncestorContainer
        : range.commonAncestorContainer.parentElement;
    const field = el?.closest('[data-areq-field]')?.getAttribute('data-areq-field');
    return field === 'title' || field === 'text' ? field : null;
  };

  const editable = () =>
    proposed()
      ? 'cursor-text rounded hover:bg-surface-hover/60 hover:outline-1 hover:outline-dashed hover:outline-bdr'
      : '';

  const body = () => (
    <>
      <header class="flex items-start gap-1.5">
        <Show
          when={editing() === 'title' && proposed()}
          fallback={
            <h4
              class={`min-w-0 flex-1 text-[13px] font-medium leading-snug text-heading outline-offset-1 ${editable()}`}
              data-areq-field="title"
              data-testid={`areq-title-${key()}`}
              title={proposed() ? 'Click to edit' : undefined}
              onClick={() => startEditing('title')}
            >
              {a().title}
            </h4>
          }
        >
          {/* An auto-growing one-line editor in the title's own type: a long
              title wraps instead of scrolling its start out of view (RSB-16). */}
          <div class="flex min-w-0 flex-1 flex-col gap-0.5">
            <textarea
              ref={el =>
                setTimeout(() => {
                  el.focus();
                  growToFit(el);
                }, 0)
              }
              rows={1}
              class="w-full resize-none rounded border border-brand bg-surface-card px-1 py-0.5 text-[13px] font-medium leading-snug text-heading focus:outline-none"
              value={a().title}
              disabled={busy()}
              data-testid={`areq-title-editor-${key()}`}
              aria-label="AREQ title"
              onInput={e => growToFit(e.currentTarget)}
              onKeyDown={editKeys('title')}
              onBlur={blurSave('title')}
            />
            <p class="text-[11px] text-muted">Enter saves · Esc cancels</p>
          </div>
        </Show>
        <span
          class={`chip ${STAGE_CHIP[a().stage] ?? 'chip-neutral'}`}
          data-testid={`areq-stage-${key()}`}
        >
          {stageLabel(a().stage)}
        </span>
        <Show when={a().stuck}>
          <span class="chip chip-error" data-testid={`areq-stuck-${key()}`}>
            stuck
          </span>
        </Show>
      </header>

      <Show
        when={editing() === 'text' && proposed()}
        fallback={
          <Show
            when={expanded()}
            fallback={
              <p
                class="line-clamp-3 cursor-pointer text-(length:--content-prose-size) leading-(--content-prose-line) text-secondary"
                data-areq-field="text"
                data-testid={`areq-excerpt-${key()}`}
                title="Click to expand"
                onClick={() => {
                  if (!selecting()) setExpanded(true);
                }}
              >
                {excerpt()}
              </p>
            }
          >
            <div
              class={`space-y-1.5 text-(length:--content-prose-size) leading-(--content-prose-line) text-secondary outline-offset-2 ${editable()}`}
              data-areq-field="text"
              data-testid={`areq-text-${key()}`}
              title={proposed() ? 'Click to edit' : undefined}
              onClick={() => startEditing('text')}
            >
              <For each={paragraphs()}>
                {para => <p class="whitespace-pre-line break-words">{para}</p>}
              </For>
            </div>
          </Show>
        }
      >
        <textarea
          ref={el =>
            setTimeout(() => {
              el.focus();
              growToFit(el);
            }, 0)
          }
          class="w-full resize-none rounded border border-brand bg-surface-card p-1.5 text-(length:--content-prose-size) leading-(--content-prose-line) text-heading focus:outline-none"
          rows={4}
          value={reflowText(a().text)}
          disabled={busy()}
          data-testid={`areq-editor-${key()}`}
          aria-label="AREQ text"
          onInput={e => growToFit(e.currentTarget)}
          onKeyDown={editKeys('text')}
          onBlur={blurSave('text')}
        />
        <p class="text-[11px] text-muted">Enter saves · Shift+Enter new line · Esc cancels</p>
      </Show>
    </>
  );

  return (
    <article
      // The sidebars' one card surface (SESSION_CARD_SURFACE: raised, a
      // >= 3:1 edge); a proposed AREQ keeps its brand edge.
      class={`flex min-w-0 flex-col gap-1 rounded-lg border p-2.5 ${
        a().stage === 'proposed' ? 'border-brand/60 bg-surface-elevated' : SESSION_CARD_SURFACE
      }`}
      data-testid={`areq-card-${key()}`}
      data-stage={a().stage}
    >
      <Show
        when={props.onComment}
        fallback={<div class="flex min-w-0 flex-col gap-1">{body()}</div>}
      >
        {onComment => (
          <SelectionComment<AreqField>
            describe={describe}
            destination={
              a().conversationId ? 'in the conversation it came from' : 'in a new conversation'
            }
            onSend={(selection, comment) => onComment()(a(), selection, comment)}
            {...(props.initialComment ? { initial: props.initialComment } : {})}
            class="flex min-w-0 flex-col gap-1"
          >
            {body()}
          </SelectionComment>
        )}
      </Show>

      <div class="flex min-w-0 items-center gap-1 font-mono text-[11px] text-muted">
        <span class="flex-none text-secondary">{a().id ?? 'new'}</span>
        <span class="min-w-0 truncate" title={`${a().repo} · ${a().specPath ?? ''}`}>
          · {a().repo}
          {a().specPath ? ` · ${a().specPath}` : ''}
        </span>
      </div>

      <Show when={a().origin}>
        <p class="line-clamp-1 text-[11px] italic text-muted" title={a().origin ?? ''}>
          {a().origin}
        </p>
      </Show>

      <Show when={a().stage !== 'proposed'}>
        <div class="flex flex-wrap gap-x-2 gap-y-0.5 text-[11px] text-muted">
          <Show when={ageInStage(a().stageSince, Date.now())}>
            {age => <span>{age()} in stage</span>}
          </Show>
          <Show when={a().initiative}>{i => <span>{i()}</span>}</Show>
          <Show when={a().milestones.length > 0}>
            <span
              class="font-mono"
              title={a()
                .milestones.map(m => m.file)
                .join('\n')}
            >
              {a()
                .milestones.map(m => m.id)
                .join(', ')}
            </span>
          </Show>
          <Show when={a().sessions.length > 0}>
            <span>
              <For each={a().sessions}>
                {(s, i) => (
                  <>
                    {i() > 0 ? ', ' : ''}
                    <button
                      type="button"
                      class="hover:text-brand"
                      onClick={() => props.onOpenSession?.(s)}
                    >
                      {s}
                    </button>
                  </>
                )}
              </For>
            </span>
          </Show>
        </div>
      </Show>

      <Show when={failure()}>
        {message => <p class="text-[11px] text-status-error-text">{message()}</p>}
      </Show>

      <footer
        ref={el => (actions = el)}
        // Safari does not focus a clicked button: keep the field's focus so no blur saves first.
        onMouseDown={e => {
          if (editing()) e.preventDefault();
        }}
        class="mt-1 flex flex-wrap items-center gap-2"
      >
        <Show when={proposed()}>
          <button
            type="button"
            class={BTN_PRIMARY}
            disabled={busy()}
            data-testid={`areq-approve-${key()}`}
            onClick={() => act(api => api.approveAreq(key()))}
          >
            Approve
          </button>
          <button
            type="button"
            class={BTN}
            disabled={busy()}
            data-testid={`areq-reject-${key()}`}
            onClick={() => act(api => api.rejectAreq(key()))}
          >
            Reject
          </button>
        </Show>
        <Show when={props.onSendComment}>
          <button
            type="button"
            class={BTN_GHOST}
            data-testid={`areq-comment-${key()}`}
            title={`Comment to the Manager ${a().conversationId ? 'in the conversation it came from' : 'in a new conversation'}: on the selected text, or on the whole AREQ`}
            // Keep the selection: a mouse-down on a button would clear it first.
            onMouseDown={e => e.preventDefault()}
            onClick={openComment}
          >
            Comment
          </button>
        </Show>
        <Show when={expanded() || long()}>
          <button
            type="button"
            class={`${BTN_GHOST} ml-auto`}
            data-testid={`areq-expand-${key()}`}
            aria-expanded={expanded()}
            onClick={() => setExpanded(v => !v)}
          >
            {expanded() ? 'less ▴' : 'more ▾'}
          </button>
        </Show>
      </footer>

      <Show when={draft()}>
        {d => (
          <div
            class="mt-1 rounded-md border border-bdr bg-surface-card p-2 text-xs"
            data-testid={`areq-comment-composer-${key()}`}
          >
            <p class="mb-1 line-clamp-2 text-[11px] text-muted">
              {d().quote ? `Regarding "${d().quote}"` : `Regarding the whole AREQ`}
            </p>
            <Show
              when={draftState() !== 'sent'}
              fallback={
                <p
                  class="py-1 text-[color-mix(in_oklab,var(--status-success)_62%,var(--text-primary))]"
                  data-testid={`areq-comment-sent-${key()}`}
                >
                  Sent to the Manager.
                </p>
              }
            >
              <textarea
                ref={el => setTimeout(() => el.focus(), 0)}
                class="w-full resize-y rounded border border-bdr-interactive bg-surface-input p-1.5 text-xs text-heading focus:border-brand focus:outline-none"
                rows={2}
                placeholder="Your comment for the Manager…"
                aria-label="Comment for the Manager"
                value={draftText()}
                data-testid={`areq-comment-input-${key()}`}
                onInput={e => setDraftText(e.currentTarget.value)}
                onKeyDown={e => {
                  if (e.key === 'Escape') {
                    e.preventDefault();
                    setDraft(undefined);
                  } else if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
                    e.preventDefault();
                    void sendComment();
                  }
                }}
              />
              <Show when={draftError()}>
                {message => <p class="mt-1 text-status-error-text">{message()}</p>}
              </Show>
              <div class="mt-1.5 flex items-center justify-end gap-2">
                <button
                  type="button"
                  class="btn btn-secondary btn-sm h-7"
                  onClick={() => setDraft(undefined)}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  class={BTN_PRIMARY}
                  disabled={draftState() === 'sending' || draftText().trim() === ''}
                  data-testid={`areq-comment-send-${key()}`}
                  onClick={() => void sendComment()}
                >
                  {draftState() === 'sending' ? 'Sending…' : 'Send'}
                </button>
              </div>
            </Show>
          </div>
        )}
      </Show>
    </article>
  );
}
