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
 * in the conversation the AREQ came from (only with `onComment`).
 */

import { For, Show, createSignal, type JSX } from 'solid-js';

import type { Areq, ChangesApi } from './changes-api';
import { ageInStage, reflowParagraphs, reflowText, stageLabel } from './changes-vm';
import { SelectionComment, type SelectedRange } from './SelectionComment';

export type AreqField = 'title' | 'text';

export interface AreqCardProps {
  areq: Areq;
  /** Needed for a proposed AREQ's approve, reject and reword. */
  api?: ChangesApi;
  /** Re-reads the ledger after an action. */
  onChanged?: () => Promise<void>;
  /** Sends a range comment to the Manager; without it no comment is offered. */
  onComment?: (areq: Areq, selection: SelectedRange<AreqField>, comment: string) => Promise<void>;
  onOpenConversation?: ((conversationId: string) => void) | undefined;
  onOpenSession?: ((sessionId: string) => void) | undefined;
  /** Story and test states. */
  initialExpanded?: boolean;
  initialEditing?: AreqField;
  initialComment?: SelectedRange<AreqField> & { comment?: string };
}

const BTN =
  'rounded border border-bdr px-2 py-0.5 text-xs text-secondary transition-colors hover:border-red-500/50 hover:text-red-400 disabled:opacity-50';
const BTN_PRIMARY =
  'rounded border border-cyan-500/60 bg-cyan-500/10 px-2 py-0.5 text-xs font-medium text-brand transition-colors hover:bg-cyan-500/20 disabled:opacity-50';

const STAGE_CHIP: Partial<Record<Areq['stage'], string>> = {
  proposed: 'bg-cyan-500/15 text-cyan-300',
  approved: 'bg-green-500/15 text-green-300',
  rejected: 'bg-red-500/15 text-red-300',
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
    } else if (e.key === 'Enter' && !e.shiftKey) {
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
          <input
            ref={el => setTimeout(() => el.focus(), 0)}
            class="min-w-0 flex-1 rounded border border-cyan-500/60 bg-surface-card px-1 py-0.5 text-[13px] font-medium text-heading focus:outline-none"
            value={a().title}
            disabled={busy()}
            data-testid={`areq-title-editor-${key()}`}
            aria-label="AREQ title"
            onKeyDown={editKeys('title')}
            onBlur={blurSave('title')}
          />
        </Show>
        <span
          class={`flex-none rounded px-1 text-[10px] uppercase tracking-wide ${
            STAGE_CHIP[a().stage] ?? 'bg-surface-hover text-secondary'
          }`}
          data-testid={`areq-stage-${key()}`}
        >
          {stageLabel(a().stage)}
        </span>
        <Show when={a().stuck}>
          <span
            class="flex-none rounded bg-red-500/15 px-1 text-[10px] uppercase text-red-400"
            data-testid={`areq-stuck-${key()}`}
          >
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
                class="line-clamp-3 cursor-pointer text-xs leading-relaxed text-secondary"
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
              class={`space-y-1.5 text-xs leading-relaxed text-secondary outline-offset-2 ${editable()}`}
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
              el.style.height = `${el.scrollHeight + 2}px`;
            }, 0)
          }
          class="w-full resize-none rounded border border-cyan-500/60 bg-surface-card p-1.5 text-xs leading-relaxed text-heading focus:outline-none"
          rows={4}
          value={reflowText(a().text)}
          disabled={busy()}
          data-testid={`areq-editor-${key()}`}
          aria-label="AREQ text"
          onInput={e => {
            e.currentTarget.style.height = 'auto';
            e.currentTarget.style.height = `${e.currentTarget.scrollHeight + 2}px`;
          }}
          onKeyDown={editKeys('text')}
          onBlur={blurSave('text')}
        />
        <p class="text-[10px] text-muted">Enter saves · Shift+Enter new line · Esc cancels</p>
      </Show>
    </>
  );

  return (
    <article
      class="flex min-w-0 flex-col gap-1 rounded-lg border bg-surface-page p-2.5"
      classList={{
        'border-cyan-500/40': a().stage === 'proposed',
        'border-bdr-subtle': a().stage !== 'proposed',
      }}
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

      <Show when={failure()}>{message => <p class="text-[11px] text-red-400">{message()}</p>}</Show>

      <footer
        ref={el => (actions = el)}
        // Safari does not focus a clicked button: keep the field's focus so no blur saves first.
        onMouseDown={e => {
          if (editing()) e.preventDefault();
        }}
        class="mt-0.5 flex flex-wrap items-center gap-1.5"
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
        <Show when={a().conversationId}>
          {conversation => (
            <button
              type="button"
              class="text-[11px] text-brand hover:underline"
              data-testid={`areq-conversation-${key()}`}
              onClick={() => props.onOpenConversation?.(conversation())}
            >
              conversation
            </button>
          )}
        </Show>
        <Show when={expanded() || long()}>
          <button
            type="button"
            class="ml-auto text-[11px] text-muted hover:text-heading"
            data-testid={`areq-expand-${key()}`}
            aria-expanded={expanded()}
            onClick={() => setExpanded(v => !v)}
          >
            {expanded() ? 'less ▴' : 'more ▾'}
          </button>
        </Show>
      </footer>
    </article>
  );
}
