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
 *
 * Approve, Reject and the inline edit are UI actions
 * (specs/UI-Actions-On-Session-Files.md UIA-AREQ12) when the client has the
 * action service: the card as the operator read it is the expected value, a
 * card changed since is a conflict the card explains (and the ledger is read
 * again to show it as it is), and an unreachable session changes nothing.
 * Comments are operator messages, never actions.
 */

import { For, Show, createSignal, type JSX } from 'solid-js';
import type { CommentDestination } from '@agent-harbor/webui-shared/components/common/CommentComposer';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { Areq, ChangesApi } from './changes-api';
import {
  areqExpectation,
  newIdempotencyKey,
  type UiAction,
  type UiActionOutcome,
} from './ui-actions';
import {
  ageInStage,
  areqActiveBranch,
  areqCommentText,
  reflowParagraphs,
  reflowText,
  stageLabel,
} from './changes-vm';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { CommentComposer, SelectionComment, type SelectedRange } from './SelectionComment';

/**
 * The one card of the changes sidebar (AREQs, spec changes, implementation
 * details, tests, scope rows): the left sidebar's card surface, a raised fill
 * inside a >= 3:1 boundary in both themes, so a card reads as a card on the
 * section, never as a hole cut into it.
 */
export const SIDEBAR_CARD = `rounded-lg border ${SESSION_CARD_SURFACE}`;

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

// The shared buttons (RSB-70/73), 28 px tall: Approve the one primary action,
// Reject a bordered secondary that turns to the error tone on hover, Comment
// the same bordered secondary on every card; more/less a quiet ghost (24 px)
// under the text.
const BTN = 'btn btn-secondary btn-sm h-7 hover:text-status-error-text';
const BTN_PRIMARY = 'btn btn-primary btn-sm h-7';
const BTN_GHOST = 'btn btn-ghost btn-sm';
const BTN_SECONDARY = 'btn btn-secondary btn-sm h-7';

/**
 * An editor's height follows its text: `field-sizing: content` where the
 * browser has it (it re-sizes as web fonts load, so no last line is ever
 * clipped), else measured now and again once the fonts are in (the 2 px are
 * its borders).
 */
const SIZES_ITSELF = typeof CSS !== 'undefined' && CSS.supports?.('field-sizing', 'content');
function growToFit(el: HTMLTextAreaElement): void {
  if (SIZES_ITSELF) return;
  el.style.height = 'auto';
  el.style.height = `${el.scrollHeight + 2}px`;
}
function fitEditor(el: HTMLTextAreaElement): void {
  el.focus();
  growToFit(el);
  if (!SIZES_ITSELF && typeof document !== 'undefined')
    void document.fonts?.ready.then(() => growToFit(el));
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

/** The hover hint of an editable title or text. */
const clickToEdit = () => format(t`Click to edit`);

export function AreqCard(props: AreqCardProps): JSX.Element {
  // After a conflict, the card as the holder has it now (until the ledger's next read).
  const [current, setCurrent] = createSignal<Areq | undefined>();
  const a = () => {
    const now = current();
    return now && now.key === props.areq.key ? now : props.areq;
  };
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
  const fromConversation = () => !!a().conversationId;
  const destination = (): CommentDestination =>
    fromConversation() ? 'origin-conversation' : 'new-conversation';
  const paragraphs = () => reflowParagraphs(a().text);
  const excerpt = () => paragraphs().join(' ');
  /** Whether three lines may clamp it (a heuristic: the card's width is not known here). */
  const long = () => paragraphs().length > 1 || excerpt().length > 150;

  // A retry of the same intent after an unknown or unreachable outcome keeps its key (UIA-AREQ11).
  let lastIntent: { signature: string; key: string } | undefined;

  /**
   * Runs an AREQ action through the action service, or the AREQ method when
   * the client has none; true when it was applied.
   */
  async function perform(
    action: UiAction,
    fallback: (api: ChangesApi) => Promise<unknown>,
  ): Promise<boolean> {
    const api = props.api;
    if (!api) return false;
    const service = api.actions;
    if (!service) return run(() => fallback(api));
    const signature = JSON.stringify(action);
    const key = lastIntent?.signature === signature ? lastIntent.key : newIdempotencyKey();
    lastIntent = { signature, key };
    setBusy(true);
    setFailure(undefined);
    let outcome: UiActionOutcome;
    try {
      outcome = await service.apply({ action, idempotencyKey: key });
    } catch (e) {
      outcome = { state: 'unknown', message: e instanceof Error ? e.message : String(e) };
    }
    try {
      if (outcome.state === 'applied') {
        lastIntent = undefined;
        await props.onChanged?.();
        return true;
      }
      if (outcome.state === 'conflict') {
        lastIntent = undefined;
        // The holder's explanation, then what the card did about it.
        const reason = outcome.message;
        setFailure(
          format(
            t({
              comment: 'reason: why the action conflicted, a sentence',
            })`${reason} The card now shows it as it is; act again if you still agree.`,
          ),
        );
        // Shown in place, so the explanation stays with it; without it, read the ledger again.
        if (outcome.current.areq) setCurrent(outcome.current.areq);
        else await props.onChanged?.();
        return false;
      }
      if (outcome.state === 'refused') lastIntent = undefined;
      setFailure(outcome.message);
      return false;
    } catch (e) {
      setFailure(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setBusy(false);
    }
  }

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
    if (!props.api) return;
    const patch = { [field]: next };
    const ok = await perform(
      { kind: 'areq.reword', key: key(), expect: areqExpectation(a()), patch },
      api => api.rewordAreq(key(), patch),
    );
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
  function act(kind: 'approve' | 'reject'): void {
    if (!props.api) return;
    if (editing()) cancel();
    const expect = areqExpectation(a());
    void perform(
      kind === 'approve'
        ? { kind: 'areq.approve', key: key(), expect }
        : { kind: 'areq.reject', key: key(), expect },
      api => (kind === 'approve' ? api.approveAreq(key()) : api.rejectAreq(key())),
    );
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
              class={`min-w-0 flex-1 text-[15px] font-semibold leading-snug text-heading outline-offset-1 ${editable()}`}
              data-areq-field="title"
              data-testid={`areq-title-${key()}`}
              dir="auto"
              title={proposed() ? clickToEdit() : undefined}
              onClick={() => startEditing('title')}
            >
              {a().title}
            </h4>
          }
        >
          {/* An auto-growing one-line editor in the title's own type: a long
              title wraps instead of scrolling its start out of view (RSB-16).
              Both editors' negative margins (their padding and border) keep
              the text where the static text was: the frame grows outward. */}
          <div class="flex min-w-0 flex-1 flex-col gap-0.5">
            <textarea
              ref={el => setTimeout(() => fitEditor(el), 0)}
              rows={1}
              class="-mx-[5px] -mt-[3px] w-[calc(100%+10px)] resize-none rounded border border-brand bg-surface-input px-1 py-0.5 text-[15px] font-semibold leading-snug [field-sizing:content] text-heading focus:outline-none"
              value={a().title}
              disabled={busy()}
              data-testid={`areq-title-editor-${key()}`}
              aria-label={format(t`AREQ title`)}
              dir="auto"
              onInput={e => growToFit(e.currentTarget)}
              onKeyDown={editKeys('title')}
              onBlur={blurSave('title')}
            />
            <p class="text-[11px] text-muted">
              {format(t({ comment: 'Enter and Esc are keys' })`Enter saves · Esc cancels`)}
            </p>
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
            {format(t({ ctx: 'AREQ state' })`stuck`)}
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
                // A long excerpt in a group's one wide card flows into two
                // columns (`.prose-columns`, RSB-15).
                class={`line-clamp-3 cursor-pointer text-(length:--content-prose-size) leading-(--content-prose-line) text-secondary ${long() ? 'prose-columns' : ''}`}
                data-areq-field="text"
                data-testid={`areq-excerpt-${key()}`}
                dir="auto"
                title={format(t`Click to expand`)}
                onClick={() => {
                  if (!selecting()) setExpanded(true);
                }}
              >
                {excerpt()}
              </p>
            }
          >
            <div
              class={`prose-columns space-y-1.5 text-(length:--content-prose-size) leading-(--content-prose-line) text-secondary outline-offset-2 ${editable()}`}
              data-areq-field="text"
              data-testid={`areq-text-${key()}`}
              dir="auto"
              title={proposed() ? clickToEdit() : undefined}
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
          ref={el => setTimeout(() => fitEditor(el), 0)}
          class="-mx-[7px] -mt-[7px] min-h-24 w-[calc(100%+14px)] resize-none rounded border border-brand bg-surface-input p-1.5 [field-sizing:content] text-(length:--content-prose-size) leading-(--content-prose-line) text-heading focus:outline-none"
          rows={4}
          value={reflowText(a().text)}
          disabled={busy()}
          data-testid={`areq-editor-${key()}`}
          aria-label={format(t`AREQ text`)}
          dir="auto"
          onInput={e => growToFit(e.currentTarget)}
          onKeyDown={editKeys('text')}
          onBlur={blurSave('text')}
        />
        <p class="text-[11px] text-muted">
          {format(
            t({
              comment: 'Enter, Shift+Enter and Esc are keys',
            })`Enter saves · Shift+Enter new line · Esc cancels`,
          )}
        </p>
      </Show>

      {/* The one expand control at every width (RSB-14): a labelled ghost
          button under the text, its label in the text's column, so it never
          crowds or wraps the footer's actions. */}
      <Show when={(expanded() || long()) && editing() !== 'text'}>
        <button
          type="button"
          class={`${BTN_GHOST} -ms-2 self-start gap-1`}
          data-testid={`areq-expand-${key()}`}
          aria-expanded={expanded()}
          title={expanded() ? format(t`Show less`) : format(t`Show the whole text`)}
          onClick={() => setExpanded(v => !v)}
        >
          {expanded()
            ? format(t({ ctx: 'collapse text' })`less`)
            : format(t({ ctx: 'expand text' })`more`)}
          <svg
            class={`h-3.5 w-3.5 transition-transform ${expanded() ? 'rotate-180' : ''}`}
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
            aria-hidden="true"
          >
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M19 9l-7 7-7-7"
            />
          </svg>
        </button>
      </Show>
    </>
  );

  return (
    <article
      // Every card has the one hairline frame; a proposed card is told by its
      // stage chip, not a left edge bar (RSB-14; Design-System.md, "Borders",
      // "No left edge accent bars").
      class={`${SIDEBAR_CARD} flex min-w-0 flex-col gap-1 p-inset-card`}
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
            destination={destination()}
            onSend={(selection, comment) => onComment()(a(), selection, comment)}
            {...(props.initialComment ? { initial: props.initialComment } : {})}
            class="flex min-w-0 flex-col gap-1"
          >
            {body()}
          </SelectionComment>
        )}
      </Show>

      <div class="flex min-w-0 items-center gap-1 font-mono text-[11px] text-muted" dir="ltr">
        <span class="flex-none text-secondary">
          {a().id ?? format(t({ ctx: 'an AREQ with no ID yet' })`new`)}
        </span>
        <span class="min-w-0 truncate" title={`${a().repo} · ${a().specPath ?? ''}`}>
          · {a().repo}
          {a().specPath ? ` · ${a().specPath}` : ''}
        </span>
      </div>

      <Show when={a().origin}>
        <p class="line-clamp-1 text-[11px] italic text-muted" dir="auto" title={a().origin ?? ''}>
          {a().origin}
        </p>
      </Show>

      <Show when={a().stage !== 'proposed'}>
        {/* The tag row: 12 px muted (>= 4.5:1), its items apart by "·" as the meta line's. */}
        <div class="flex flex-wrap gap-x-1.5 gap-y-0.5 text-xs text-muted [&>*+*]:before:me-1.5 [&>*+*]:before:content-['·']">
          <Show when={ageInStage(a().stageSince, Date.now())}>
            {age => (
              <span>
                {(() => {
                  const time = age();
                  return format(
                    t({ comment: 'time: a compact age such as 3d or 5h' })`${time} in stage`,
                  );
                })()}
              </span>
            )}
          </Show>
          <Show when={areqActiveBranch(a())}>{i => <span dir="ltr">{i()}</span>}</Show>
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
        {message => (
          <p
            class="text-[11px] text-status-error-text"
            role="status"
            dir="auto"
            data-testid={`areq-failure-${key()}`}
          >
            {message()}
          </p>
        )}
      </Show>

      <footer
        ref={el => (actions = el)}
        // Safari does not focus a clicked button: keep the field's focus so no blur saves first.
        onMouseDown={e => {
          if (editing()) e.preventDefault();
        }}
        // mt-auto: the footers of the cards in a grid row line up (RSB-14).
        class="mt-auto flex flex-wrap items-center gap-1.5 pt-1"
      >
        <Show when={proposed()}>
          <button
            type="button"
            class={BTN_PRIMARY}
            disabled={busy()}
            data-testid={`areq-approve-${key()}`}
            onClick={() => act('approve')}
          >
            {format(t`Approve`)}
          </button>
          <button
            type="button"
            class={BTN}
            disabled={busy()}
            data-testid={`areq-reject-${key()}`}
            onClick={() => act('reject')}
          >
            {format(t`Reject`)}
          </button>
        </Show>
        <Show when={props.onSendComment}>
          {/* One style on every card: the bordered secondary (RSB-70). */}
          <button
            type="button"
            class={BTN_SECONDARY}
            data-testid={`areq-comment-${key()}`}
            title={
              fromConversation()
                ? format(
                    t`Comment to the Manager in the conversation it came from: on the selected text, or on the whole AREQ`,
                  )
                : format(
                    t`Comment to the Manager in a new conversation: on the selected text, or on the whole AREQ`,
                  )
            }
            // Keep the selection: a mouse-down on a button would clear it first.
            onMouseDown={e => e.preventDefault()}
            onClick={openComment}
          >
            {format(t({ ctx: 'verb' })`Comment`)}
          </button>
        </Show>
      </footer>

      <Show when={draft()}>
        {d => (
          <div
            // The popover's surface and paddings, docked in the card (RSB-23).
            class="mt-1 rounded-lg border border-bdr-popup bg-surface-popup p-2.5 text-xs"
            data-testid={`areq-comment-composer-${key()}`}
          >
            <CommentComposer
              quote={d().quote}
              regarding={format(t`Regarding the whole AREQ`)}
              destination={destination()}
              value={draftText()}
              onInput={setDraftText}
              sending={draftState() === 'sending'}
              sent={draftState() === 'sent'}
              error={draftError()}
              onCancel={() => setDraft(undefined)}
              onSend={() => void sendComment()}
              testId={part => `areq-comment-${part}-${key()}`}
            />
          </div>
        )}
      </Show>
    </article>
  );
}
