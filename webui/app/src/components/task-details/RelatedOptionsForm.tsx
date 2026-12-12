/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The questions of a related-options request drawn as one decision
 * (specs/Agent-Feedback.md § "Related options"):
 *
 * - An option whose requirement is not met looks unavailable (`aria-disabled`,
 *   still focusable) and shows its reason ("needs Scope: Fleet-wide") with a
 *   **Choose Scope: Fleet-wide** link that makes that choice; choosing the
 *   option itself does nothing until then.
 * - A choice whose requirement stops holding is cleared, and its question shows
 *   "Cleared: needs Scope: Per run" with **Undo** until the next change.
 * - A question none of whose options is available yet appears once an earlier
 *   choice opens it, one level deep.
 * - Two single-select questions in which every option of the second requires
 *   options of the first are a matrix (rows by columns, each cell one choice of
 *   both, named "<row> × <column>", arrow keys skipping the cells that cannot be
 *   chosen), drawn only when it fits the form and never below 600 px.
 * - Every height change goes through the shared size-change helper, so it
 *   follows `ui.motion` and `ui.motionSpeed`.
 *
 * The rules live in webui-shared (`viewmodel/related-options`); this file only
 * draws them. The selection is owned by the caller, which submits it.
 */

import { For, Index, Show, createMemo, createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import { animateHeightChanges } from '@agent-harbor/webui-shared/lib/motion';
import {
  choiceKey,
  choiceOfKey,
  chooseAll,
  isAvailable,
  matrixCellAvailable,
  matrixFits,
  matrixPairs,
  moveInMatrix,
  requiresReferences,
  choiceOfReference,
  toggleChoice,
  undoLastChange,
  visibleQuestions,
  type MatrixKey,
  type MatrixPair,
  type RelatedOptions,
  type RelatedSelection,
} from '@agent-harbor/webui-shared/viewmodel/related-options';
import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';
import { currentLocalizer, format, t, useProvidedLocalizer } from '@agent-harbor/webui-shared/l10n';

import { LinkifiedText } from '@agent-harbor/webui-shared/components/task-details/LinkifiedText';

import { createDescriptionLinks, type DescriptionLinker } from '../../lib/description-links';

export interface RelatedOptionsFormProps {
  feedbackId: string;
  related: RelatedOptions;
  selection: RelatedSelection;
  onChange: (next: RelatedSelection) => void;
  /** Finds the links in an option's description (`lib/description-links`). */
  linkify?: DescriptionLinker | undefined;
  /** Opens a linked file in the files sidebar. */
  onOpenFile?: ((target: LinkTarget) => void) | undefined;
}

/**
 * `references` as one alternative ("A or B"), joined the way the interface's
 * language joins alternatives (`Intl.ListFormat`, type `disjunction`:
 * https://developer.mozilla.org/docs/Web/JavaScript/Reference/Global_Objects/Intl/ListFormat).
 */
function anyOf(references: readonly string[]): string {
  const locale = (useProvidedLocalizer() ?? currentLocalizer()).locale;
  return new Intl.ListFormat(locale, { type: 'disjunction' }).format(references);
}

/** The window's width, followed while the form is open. */
function windowWidth(): () => number {
  const read = () => (typeof window === 'undefined' ? 1280 : window.innerWidth);
  const [width, setWidth] = createSignal(read());
  onMount(() => {
    const onResize = () => setWidth(read());
    window.addEventListener('resize', onResize);
    onCleanup(() => window.removeEventListener('resize', onResize));
  });
  return width;
}

export function RelatedOptionsForm(props: RelatedOptionsFormProps): JSX.Element {
  let box: HTMLDivElement | undefined;
  let content: HTMLDivElement | undefined;
  const [formWidth, setFormWidth] = createSignal(0);
  const viewport = windowWidth();

  onMount(() => {
    if (!box || !content) return;
    onCleanup(animateHeightChanges(box, content));
    setFormWidth(content.getBoundingClientRect().width);
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => setFormWidth(content!.getBoundingClientRect().width));
    observer.observe(content);
    onCleanup(() => observer.disconnect());
  });

  const chosen = createMemo(() => new Set(props.selection.chosen));
  const visible = createMemo(() => visibleQuestions(props.related, props.selection));
  // The matrices drawn now: each pair whose columns fit the form's width.
  const matrices = createMemo(() =>
    matrixPairs(props.related).filter(pair =>
      matrixFits(formWidth(), viewport(), props.related.questions[pair.column]!.options.length),
    ),
  );
  const matrixOfRow = (q: number) => matrices().find(pair => pair.row === q);
  const inMatrixColumn = (q: number) => matrices().some(pair => pair.column === q);

  const choose = (reference: string) => {
    const choice = choiceOfReference(props.related, reference);
    if (choice) props.onChange(chooseAll(props.related, props.selection, [choice]));
  };

  const clearedIn = (q: number) =>
    props.selection.cleared.filter(cleared => cleared.choice.q === q);

  return (
    <div ref={box} class="overflow-hidden" data-testid="related-options">
      <div ref={content} class="grid gap-3 pt-2">
        <Index each={props.related.questions}>
          {(question, q) => (
            <Show when={visible()[q] && !inMatrixColumn(q)}>
              <fieldset
                class="m-0 min-w-0 border-0 p-0"
                data-testid="related-question"
                data-header={question().header}
              >
                <legend class="mb-1 p-0 text-sm text-primary">
                  <span class="font-semibold" dir="auto">
                    {question().header}
                  </span>
                  <span class="text-secondary">
                    {' '}
                    — <span dir="auto">{question().question}</span>
                  </span>
                  <Show when={matrixOfRow(q)}>
                    {pair => (
                      <span class="text-secondary">
                        {' '}
                        /{' '}
                        <span class="font-semibold" dir="auto">
                          {props.related.questions[pair().column]!.header}
                        </span>{' '}
                        — <span dir="auto">{props.related.questions[pair().column]!.question}</span>
                      </span>
                    )}
                  </Show>
                </legend>
                <For
                  each={[
                    ...clearedIn(q),
                    ...(matrixOfRow(q) ? clearedIn(matrixOfRow(q)!.column) : []),
                  ]}
                >
                  {cleared => (
                    <p
                      class="m-0 mb-1 flex flex-wrap items-center gap-2 text-xs text-status-warning-text"
                      role="status"
                      data-testid="related-cleared"
                    >
                      <span
                        title={(() => {
                          const question = props.related.questions[cleared.choice.q]!;
                          const header = question.header;
                          const option = question.options[cleared.choice.o]!.label;
                          return format(
                            t({
                              comment:
                                "A choice cleared because its requirement stopped holding; header is the agent's question header, option the cleared option",
                            })`${header}: ${option} was cleared`,
                          );
                        })()}
                      >
                        {(() => {
                          const requirement = cleared.needs;
                          return format(
                            t({
                              comment:
                                'A cleared choice; requirement is the choice it needs, as "header: option" (e.g. Scope: Per run)',
                            })`Cleared: needs ${requirement}`,
                          );
                        })()}
                      </span>
                      <button
                        type="button"
                        class="btn btn-ghost btn-sm"
                        data-testid="related-undo"
                        onClick={() => props.onChange(undoLastChange(props.selection))}
                      >
                        {format(t`Undo`)}
                      </button>
                    </p>
                  )}
                </For>
                <Show
                  when={matrixOfRow(q)}
                  fallback={
                    <OptionList
                      feedbackId={props.feedbackId}
                      related={props.related}
                      q={q}
                      chosen={chosen()}
                      onToggle={o =>
                        props.onChange(toggleChoice(props.related, props.selection, { q, o }))
                      }
                      onChooseRequirement={choose}
                      linkify={props.linkify}
                      onOpenFile={props.onOpenFile}
                    />
                  }
                >
                  {pair => (
                    <Matrix
                      feedbackId={props.feedbackId}
                      linkify={props.linkify}
                      onOpenFile={props.onOpenFile}
                      related={props.related}
                      pair={pair()}
                      selection={props.selection}
                      onChoose={(r, c) =>
                        props.onChange(
                          chooseAll(props.related, props.selection, [
                            { q: pair().row, o: r },
                            { q: pair().column, o: c },
                          ]),
                        )
                      }
                    />
                  )}
                </Show>
              </fieldset>
            </Show>
          )}
        </Index>
      </div>
    </div>
  );
}

/** One question's options: radios (or checkboxes), each with its description and reason. */
function OptionList(props: {
  feedbackId: string;
  related: RelatedOptions;
  q: number;
  chosen: ReadonlySet<string>;
  onToggle: (o: number) => void;
  onChooseRequirement: (reference: string) => void;
  linkify?: DescriptionLinker | undefined;
  onOpenFile?: ((target: LinkTarget) => void) | undefined;
}): JSX.Element {
  const question = () => props.related.questions[props.q]!;
  return (
    <Index each={question().options}>
      {(option, o) => {
        const key = () => choiceKey({ q: props.q, o });
        const checked = () => props.chosen.has(key());
        const available = () =>
          checked() || isAvailable(props.related, { q: props.q, o }, props.chosen);
        const id = () => `related-${props.feedbackId}-${props.q}-${o}`;
        return (
          <div
            class="py-1"
            data-testid="related-option"
            data-reference={`${question().header}: ${option().label}`}
            data-available={available() ? 'true' : 'false'}
          >
            <label
              for={id()}
              class="flex items-center gap-2 text-sm"
              classList={{
                'cursor-pointer text-primary': available(),
                'cursor-not-allowed text-muted': !available(),
              }}
            >
              <input
                id={id()}
                type={question().multiSelect ? 'checkbox' : 'radio'}
                name={`related-${props.feedbackId}-${props.q}`}
                checked={checked()}
                data-option={o}
                aria-disabled={available() ? undefined : 'true'}
                aria-describedby={available() ? undefined : `${id()}-reason`}
                classList={{ 'opacity-50': !available() }}
                onClick={event => {
                  // The selection decides what is checked: an unavailable
                  // option stays focusable but choosing it changes nothing, so
                  // the browser's own toggle is put back to the state's. (Not
                  // `preventDefault`, which restores the pre-click state after
                  // this handler and would undo a real change too.)
                  props.onToggle(o);
                  // A radio's native toggle also unchecked its siblings, whose
                  // state may not have changed: resync the whole question.
                  const group = event.currentTarget.closest('fieldset') ?? event.currentTarget;
                  group.querySelectorAll<HTMLInputElement>('input[data-option]').forEach(input => {
                    input.checked = props.chosen.has(
                      choiceKey({ q: props.q, o: Number(input.dataset['option']) }),
                    );
                  });
                  event.currentTarget.checked = checked();
                }}
              />
              <span dir="auto">{option().label}</span>
            </label>
            <Show when={option().description}>
              {description => (
                <p class="mb-0 ms-6 mt-0.5 max-w-[72ch] text-[13px] text-secondary" dir="auto">
                  <Description
                    text={description()}
                    linkify={props.linkify}
                    onOpenFile={props.onOpenFile}
                  />
                </p>
              )}
            </Show>
            <Show when={!available()}>
              <p
                id={`${id()}-reason`}
                class="mb-0 ms-6 mt-0.5 flex flex-wrap items-center gap-x-2 text-xs text-secondary"
                data-testid="related-option-reason"
              >
                <span>
                  {(() => {
                    const requirement = anyOf(requiresReferences(option().requires));
                    return format(
                      t({
                        comment:
                          'Why an option is unavailable; requirement is the choice(s) it needs, as "header: option" (e.g. Scope: Fleet-wide)',
                      })`needs ${requirement}`,
                    );
                  })()}
                </span>
                <For each={requiresReferences(option().requires)}>
                  {reference => (
                    <button
                      type="button"
                      class="cursor-pointer border-0 bg-transparent p-0 text-xs text-brand underline hover:no-underline focus-ring"
                      data-testid="related-choose-requirement"
                      onClick={() => props.onChooseRequirement(reference)}
                    >
                      {format(
                        t({
                          comment:
                            'Makes the choice an option needs; reference is "header: option" (e.g. Scope: Fleet-wide)',
                        })`Choose ${reference}`,
                      )}
                    </button>
                  )}
                </For>
              </p>
            </Show>
          </div>
        );
      }}
    </Index>
  );
}

/**
 * Two questions as one grid: a row per option of the first, a column per
 * option of the second. It follows the ARIA grid pattern
 * (https://www.w3.org/WAI/ARIA/apg/patterns/grid/): each `gridcell` is itself
 * the focusable control, with its "row × column" name, `aria-selected` and
 * `aria-disabled`, and there is no button inside it to carry a second role and
 * state. One cell is in the tab order (roving `tabindex`: the chosen one, else
 * the first that can be chosen); the arrow keys move between cells that can be
 * chosen, and Enter or Space chooses the cell.
 */
function Matrix(props: {
  feedbackId: string;
  related: RelatedOptions;
  pair: MatrixPair;
  selection: RelatedSelection;
  onChoose: (r: number, c: number) => void;
  linkify?: DescriptionLinker | undefined;
  onOpenFile?: ((target: LinkTarget) => void) | undefined;
}): JSX.Element {
  const rows = () => props.related.questions[props.pair.row]!;
  const columns = () => props.related.questions[props.pair.column]!;
  const available = createMemo(() =>
    rows().options.map((_, r) =>
      columns().options.map((_, c) =>
        matrixCellAvailable(props.related, props.pair, props.selection, r, c),
      ),
    ),
  );
  const chosenCell = createMemo((): [number, number] | undefined => {
    const row = props.selection.chosen.map(choiceOfKey).find(choice => choice.q === props.pair.row);
    const column = props.selection.chosen
      .map(choiceOfKey)
      .find(choice => choice.q === props.pair.column);
    return row && column ? [row.o, column.o] : undefined;
  });
  const [focus, setFocus] = createSignal<[number, number] | undefined>(undefined);
  const tabStop = createMemo((): [number, number] => {
    const current = focus() ?? chosenCell();
    if (current) return current;
    for (let r = 0; r < available().length; r++)
      for (let c = 0; c < available()[r]!.length; c++) if (available()[r]![c]) return [r, c];
    return [0, 0];
  });
  const cells: HTMLTableCellElement[][] = [];
  // A column's description shows under its header, where touch and keyboard
  // users see it too, and each of its cells points to it.
  const columnDescriptionId = (c: number) =>
    `related-${props.feedbackId}-${props.pair.column}-${c}-description`;

  const onKeyDown = (event: KeyboardEvent, r: number, c: number) => {
    // The cell is the control (the grid pattern), so it answers Enter and
    // Space itself: https://www.w3.org/WAI/ARIA/apg/patterns/grid/
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      if (available()[r]?.[c]) props.onChoose(r, c);
      return;
    }
    if (!['ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight'].includes(event.key)) return;
    event.preventDefault();
    const next = moveInMatrix(available(), [r, c], event.key as MatrixKey);
    setFocus(next);
    cells[next[0]]?.[next[1]]?.focus();
  };

  return (
    // No cell has a border (the operator's rule of fewer high-contrast
    // borders): the cells are fills, separated by the table's gap, and the
    // focus ring alone shows focus.
    <table
      role="grid"
      class="w-full border-separate border-spacing-1 text-sm"
      data-testid="related-matrix"
    >
      <thead>
        <tr>
          <th scope="col" class="w-40 p-1 text-start text-xs font-medium text-secondary">
            {rows().header} \ {columns().header}
          </th>
          <Index each={columns().options}>
            {(column, c) => (
              <th
                scope="col"
                class="p-1 text-start align-bottom text-xs font-medium text-secondary"
                dir="auto"
              >
                {column().label}
                <Show when={column().description}>
                  {description => (
                    <span id={columnDescriptionId(c)} class="block font-normal">
                      <Description
                        text={description()}
                        linkify={props.linkify}
                        onOpenFile={props.onOpenFile}
                      />
                    </span>
                  )}
                </Show>
              </th>
            )}
          </Index>
        </tr>
      </thead>
      <tbody>
        <Index each={rows().options}>
          {(row, r) => (
            <tr>
              <th scope="row" class="p-1 text-start align-top font-normal text-primary" dir="auto">
                {row().label}
                <Show when={row().description}>
                  {description => (
                    <span class="block text-[13px] text-secondary">
                      <Description
                        text={description()}
                        linkify={props.linkify}
                        onOpenFile={props.onOpenFile}
                      />
                    </span>
                  )}
                </Show>
              </th>
              <Index each={columns().options}>
                {(column, c) => {
                  const can = () => available()[r]?.[c] ?? false;
                  const chosen = () => chosenCell()?.[0] === r && chosenCell()?.[1] === c;
                  const stop = () => tabStop()[0] === r && tabStop()[1] === c;
                  return (
                    <td
                      ref={el => {
                        (cells[r] ??= [])[c] = el;
                      }}
                      role="gridcell"
                      tabIndex={stop() ? 0 : -1}
                      aria-label={`${row().label} × ${column().label}`}
                      aria-selected={chosen() ? 'true' : 'false'}
                      aria-disabled={can() ? undefined : 'true'}
                      aria-describedby={column().description ? columnDescriptionId(c) : undefined}
                      data-testid="related-matrix-cell"
                      data-available={can() ? 'true' : 'false'}
                      class="h-8 rounded text-center text-xs focus-ring"
                      classList={{
                        'cursor-pointer bg-surface-input text-primary hover:bg-surface-hover':
                          can() && !chosen(),
                        'cursor-pointer bg-brand text-on-brand': chosen(),
                        'cursor-not-allowed bg-surface-inset text-muted': !can(),
                      }}
                      onFocus={() => setFocus([r, c])}
                      onKeyDown={event => onKeyDown(event, r, c)}
                      onClick={() => {
                        if (can()) props.onChoose(r, c);
                      }}
                    >
                      <span aria-hidden="true">{chosen() ? '●' : can() ? '' : '—'}</span>
                    </td>
                  );
                }}
              </Index>
            </tr>
          )}
        </Index>
      </tbody>
    </table>
  );
}

/**
 * An option's description, drawn by the activity feed's renderer once its
 * links are resolved (plain text until then), so a path with several
 * candidates asks which one to open, as it does in the feed.
 */
export function Description(props: {
  text: string;
  linkify?: DescriptionLinker | undefined;
  onOpenFile?: ((target: LinkTarget) => void) | undefined;
}): JSX.Element {
  const links = createDescriptionLinks(
    () => props.text,
    () => props.linkify,
  );
  return (
    <LinkifiedText
      text={props.text}
      spans={links().spans}
      urls={links().urls}
      {...(props.onOpenFile ? { onOpenFileLink: props.onOpenFile } : {})}
    />
  );
}
