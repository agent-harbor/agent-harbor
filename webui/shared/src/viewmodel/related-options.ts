/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Related options: an `options` feedback request that asks up to four
 * questions together, whose options may `requires` choices in other questions
 * (specs/Agent-Feedback.md § "Related options").
 *
 * The rules are the server's (crates/ah-rest-api-contract/src/related_options.rs),
 * mirrored here because the form must react to every click without a round
 * trip: which option can be chosen next to the current choices, which choices
 * an earlier change cleared, which questions are revealed, and when two
 * questions are drawn as a matrix. Both implementations run the same test
 * vectors (crates/ah-rest-api-contract/tests/fixtures/related_options_vectors.json)
 * and spell every refusal identically; the server checks the submitted answer
 * anyway, so this mirror only shapes the form.
 */

import type { FeedbackQuestion, FeedbackRequires } from '@agent-harbor/rest-client';

import { format, t, tn } from '../l10n';

/** The most questions one request asks together. */
export const MAX_RELATED_QUESTIONS = 4;
/** The most options one question offers (the CLI letters them a–z). */
export const MAX_OPTIONS_PER_QUESTION = 26;
/** Below this window width the matrix is never drawn (specs: "always below 600 px"). */
export const MATRIX_MIN_WINDOW_WIDTH = 600;
/** The width the matrix's row labels take. */
export const MATRIX_ROW_HEADER_WIDTH = 160;
/** The narrowest a matrix column may be and still read. */
export const MATRIX_MIN_COLUMN_WIDTH = 112;

/** A choice: the index of a question and of one of its options. */
export interface Choice {
  q: number;
  o: number;
}

/** A choice's key in a set of choices. */
export function choiceKey(choice: Choice): string {
  return `${choice.q}:${choice.o}`;
}

/** The choice a key names. */
export function choiceOfKey(key: string): Choice {
  const [q, o] = key.split(':').map(Number);
  return { q: q ?? 0, o: o ?? 0 };
}

/**
 * How a choice is written: `"<header>: <label>"`. This is the reference
 * syntax of `requires` (matched by string), so it stays as it is in every
 * locale.
 */
export function choiceReference(header: string, label: string): string {
  return `${header}: ${label}`;
}

/** The references a `requires` names, in the order written. */
export function requiresReferences(requires: FeedbackRequires | undefined): string[] {
  if (requires === undefined) return [];
  return typeof requires === 'string' ? [requires] : [...requires];
}

/** The questions of a request with every `requires` resolved to choices. */
export interface RelatedOptions {
  questions: readonly FeedbackQuestion[];
  /** `requirements[q][o]`: the choices any one of which option `o` of `q` needs. */
  requirements: Choice[][][];
}

export type ResolveResult = { ok: true; related: RelatedOptions } | { ok: false; error: string };

/** The reference of a choice. */
export function referenceOf(related: RelatedOptions, choice: Choice): string {
  const question = related.questions[choice.q]!;
  return choiceReference(question.header, question.options[choice.o]!.label);
}

/**
 * Alternatives as read to the user: "A", "A or B", "A or B or C" (each
 * alternative a choice reference).
 */
export function alternativesText(alternatives: readonly string[]): string {
  if (alternatives.length === 0) return '';
  let text = alternatives[0]!;
  for (const alternative of alternatives.slice(1)) {
    const earlier = text;
    text = format(
      t({
        comment:
          'Choices any one of which is needed. earlier: one or more choices already joined this way; alternative: one more choice (both are "Question: Option" references)',
      })`${earlier} or ${alternative}`,
    );
  }
  return text;
}

/**
 * Read a request's questions: check their shape, resolve every `requires`, and
 * refuse a request in which some option can never be chosen, naming it.
 *
 * The refusals are shown in the form; in English they are spelled exactly as
 * the server spells them (the shared vectors check both).
 */
export function resolveRelatedOptions(questions: readonly FeedbackQuestion[]): ResolveResult {
  const fail = (error: string): ResolveResult => ({ ok: false, error });
  if (questions.length === 0)
    return fail(format(t`A related-options request asks at least one question`));
  if (questions.length > MAX_RELATED_QUESTIONS) {
    const max = MAX_RELATED_QUESTIONS;
    return fail(
      format(
        tn(
          'A related-options request asks at most {$max} questions',
          'A related-options request asks at most {$max} questions',
          { max },
          { comment: 'max: the most questions one request may ask' },
        ),
      ),
    );
  }
  const headers = new Set<string>();
  for (const question of questions) {
    // The header is the agent's own text.
    const header = question.header;
    if (header.trim() === '') return fail(format(t`Every question needs a header`));
    if (headers.has(header))
      return fail(
        format(
          t({
            comment: 'header: a question header written by the agent',
          })`Duplicate question header: ${header}`,
        ),
      );
    headers.add(header);
    if (question.question.trim() === '')
      return fail(
        format(
          t({
            comment: 'header: a question header written by the agent',
          })`Question ${header} has no text`,
        ),
      );
    if (question.options.length === 0)
      return fail(
        format(
          t({
            comment: 'header: a question header written by the agent',
          })`Question ${header} offers no options`,
        ),
      );
    if (question.options.length > MAX_OPTIONS_PER_QUESTION) {
      const max = MAX_OPTIONS_PER_QUESTION;
      return fail(
        format(
          tn(
            'Question {$header} offers more than {$max} options',
            'Question {$header} offers more than {$max} options',
            { max, header },
            {
              comment:
                'header: a question header written by the agent; max: the most options one question may offer',
            },
          ),
        ),
      );
    }
    const labels = new Set<string>();
    for (const option of question.options) {
      const label = option.label;
      if (label.trim() === '')
        return fail(
          format(
            t({
              comment: 'header: a question header written by the agent',
            })`An option of question ${header} has no label`,
          ),
        );
      if (labels.has(label))
        return fail(
          format(
            t({
              comment:
                'header: a question header written by the agent; label: an option label written by the agent',
            })`Duplicate option in question ${header}: ${label}`,
          ),
        );
      labels.add(label);
    }
  }

  const byReference = new Map<string, Choice>();
  questions.forEach((question, q) =>
    question.options.forEach((option, o) =>
      byReference.set(choiceReference(question.header, option.label), { q, o }),
    ),
  );
  const requirements: Choice[][][] = [];
  for (const question of questions) {
    const perOption: Choice[][] = [];
    for (const option of question.options) {
      const references = requiresReferences(option.requires);
      const own = choiceReference(question.header, option.label);
      if (option.requires !== undefined && references.length === 0)
        return fail(
          format(
            t({
              comment:
                'own: an option reference such as "Scope: Per run"; requires is a field name, kept in English',
            })`Option ${own} has an empty requires`,
          ),
        );
      const needs: Choice[] = [];
      for (const reference of references) {
        const choice = byReference.get(reference);
        if (!choice)
          return fail(
            format(
              t({
                comment:
                  'own, reference: option references such as "Scope: Per run" written by the agent',
              })`Option ${own} requires ${reference}, which is not an option of this request`,
            ),
          );
        needs.push(choice);
      }
      perOption.push(needs);
    }
    requirements.push(perOption);
  }

  const related: RelatedOptions = { questions, requirements };
  const possible = possibleChoices(related);
  for (let q = 0; q < questions.length; q++) {
    const question = questions[q]!;
    for (let o = 0; o < question.options.length; o++) {
      if (!possible.has(choiceKey({ q, o }))) {
        const option = question.options[o]!;
        const reference = choiceReference(question.header, option.label);
        const requirement = alternativesText(requiresReferences(option.requires));
        return fail(
          format(
            t({
              comment:
                'reference: an option reference such as "Scope: Per run"; requirement: the choices it needs, joined with "or"',
            })`Option ${reference} can never be chosen: no answer meets its requirement (${requirement})`,
          ),
        );
      }
    }
  }
  return { ok: true, related };
}

/** Whether `choice` can be chosen beside `chosen` (keys): its requirement is met. */
export function isAvailable(
  related: RelatedOptions,
  choice: Choice,
  chosen: ReadonlySet<string>,
): boolean {
  const needs = related.requirements[choice.q]?.[choice.o] ?? [];
  return needs.length === 0 || needs.some(need => chosen.has(choiceKey(need)));
}

/**
 * Every choice some valid answer contains (keys): the server's search, a
 * depth-first growth of an answer from each option until every requirement in
 * it is met without contradicting a single-select answer.
 */
export function possibleChoices(related: RelatedOptions): Set<string> {
  const choices: Choice[] = [];
  related.questions.forEach((question, q) =>
    question.options.forEach((_, o) => choices.push({ q, o })),
  );
  const index = new Map(choices.map((choice, i) => [choiceKey(choice), i]));
  const needs = choices.map(choice =>
    (related.requirements[choice.q]?.[choice.o] ?? []).map(need => index.get(choiceKey(need))!),
  );
  const rivals = choices.map((choice, i) =>
    related.questions[choice.q]!.multiSelect
      ? []
      : choices.flatMap((other, j) => (other.q === choice.q && j !== i ? [j] : [])),
  );
  const seen = new Set<string>();
  const grow = (answer: Set<number>): Set<number> | null => {
    const key = [...answer].sort((a, b) => a - b).join(',');
    if (seen.has(key)) return null;
    seen.add(key);
    const unmet = [...answer]
      .sort((a, b) => a - b)
      .find(i => needs[i]!.length > 0 && !needs[i]!.some(n => answer.has(n)));
    if (unmet === undefined) return answer;
    for (const n of [...needs[unmet]!].sort((a, b) => a - b)) {
      if (rivals[n]!.some(r => answer.has(r))) continue;
      const found = grow(new Set([...answer, n]));
      if (found) return found;
    }
    return null;
  };
  const possible = new Set<number>();
  for (let target = 0; target < choices.length; target++) {
    if (possible.has(target)) continue;
    const answer = grow(new Set([target]));
    if (answer) for (const i of answer) possible.add(i);
  }
  return new Set([...possible].map(i => choiceKey(choices[i]!)));
}

/** The answers of a response: the chosen labels per header. */
export type FeedbackAnswers = Record<string, string[]>;

/**
 * Check a response payload `{ answers: { <header>: [<label>, ...] } }` the way
 * the server does; null when it would be accepted, else the server's refusal
 * (in English spelled as the server spells it).
 */
export function checkAnswers(related: RelatedOptions, response: unknown): string | null {
  const raw =
    response && typeof response === 'object'
      ? (response as { answers?: unknown }).answers
      : undefined;
  if (!raw || typeof raw !== 'object' || Array.isArray(raw))
    return format(t`A related-options response must include response.answers`);
  const listOfLabels = (header: string) =>
    format(
      t({
        comment: 'header: a question header written by the agent',
      })`The answer to ${header} must be a list of labels`,
    );
  const chosen: Choice[] = [];
  for (const [header, labels] of Object.entries(raw as Record<string, unknown>)) {
    const q = related.questions.findIndex(question => question.header === header);
    if (q < 0)
      return format(
        t({
          comment: 'header: a question header from the response',
        })`Unknown question in answers: ${header}`,
      );
    const question = related.questions[q]!;
    if (!Array.isArray(labels)) return listOfLabels(header);
    const seen = new Set<number>();
    for (const label of labels) {
      if (typeof label !== 'string') return listOfLabels(header);
      const o = question.options.findIndex(option => option.label === label);
      const reference = choiceReference(header, label);
      if (o < 0)
        return format(
          t({
            comment: 'reference: an option reference such as "Scope: Per run"',
          })`Unknown option in answers: ${reference}`,
        );
      if (seen.has(o))
        return format(
          t({
            comment: 'reference: an option reference such as "Scope: Per run"',
          })`Duplicate option in answers: ${reference}`,
        );
      seen.add(o);
      chosen.push({ q, o });
    }
    if (!question.multiSelect && labels.length > 1)
      return format(
        t({
          comment: 'header: a question header written by the agent',
        })`Question ${header} takes one answer`,
      );
  }
  if (chosen.length === 0)
    return format(t`A related-options response must answer at least one question`);
  const set = new Set(chosen.map(choiceKey));
  const ordered = [...chosen].sort((a, b) => a.q - b.q || a.o - b.o);
  for (const choice of ordered) {
    if (!isAvailable(related, choice, set)) {
      const needList = related.requirements[choice.q]![choice.o]!.map(need =>
        referenceOf(related, need),
      );
      const reference = referenceOf(related, choice);
      if (needList.length === 1) {
        const need = needList[0]!;
        return format(
          t({
            comment: 'reference, need: option references such as "Scope: Per run"',
          })`${reference} requires ${need}, which is not chosen`,
        );
      }
      const needs = needList.join(', ');
      return format(
        t({
          comment:
            'reference: an option reference such as "Scope: Per run"; needs: a comma-separated list of such references',
        })`${reference} requires one of ${needs}, which is not chosen`,
      );
    }
  }
  return null;
}

// ---------------------------------------------------------------------------
// The form's state: what is chosen, what the last change cleared.
// ---------------------------------------------------------------------------

/** A choice an earlier change cleared because its requirement stopped holding. */
export interface ClearedChoice {
  choice: Choice;
  /** What it needs, as read to the user: "Scope: Per run" (or "A or B"). */
  needs: string;
}

/** The form's selection. `cleared` and `before` last until the next change. */
export interface RelatedSelection {
  /** The chosen choices (keys), in the order they were chosen. */
  chosen: readonly string[];
  /** What the last change cleared; empty when it cleared nothing. */
  cleared: readonly ClearedChoice[];
  /** The selection before the last change, which Undo restores. */
  before?: readonly string[];
}

export const EMPTY_SELECTION: RelatedSelection = { chosen: [], cleared: [] };

/** The requirement of a choice as read to the user: "Scope: Fleet-wide" or "A or B". */
export function needsText(related: RelatedOptions, choice: Choice): string {
  return alternativesText(
    (related.requirements[choice.q]?.[choice.o] ?? []).map(need => referenceOf(related, need)),
  );
}

/** Drop every choice whose requirement no longer holds, until none is left. */
function settle(
  related: RelatedOptions,
  chosen: string[],
): { chosen: string[]; cleared: ClearedChoice[] } {
  const kept = [...chosen];
  const cleared: ClearedChoice[] = [];
  for (;;) {
    const set = new Set(kept);
    const unmet = kept.filter(key => !isAvailable(related, choiceOfKey(key), set));
    if (unmet.length === 0) break;
    for (const key of unmet) {
      kept.splice(kept.indexOf(key), 1);
      const choice = choiceOfKey(key);
      cleared.push({ choice, needs: needsText(related, choice) });
    }
  }
  return { chosen: kept, cleared };
}

/**
 * Choose (or, in a multi-select question, un-choose) `choice`. An option whose
 * requirement is not met is not chosen: the selection is returned unchanged.
 * Choosing in a single-select question replaces its answer; a choice whose
 * requirement stops holding is cleared and reported for Undo.
 */
export function toggleChoice(
  related: RelatedOptions,
  selection: RelatedSelection,
  choice: Choice,
): RelatedSelection {
  const key = choiceKey(choice);
  const current = new Set(selection.chosen);
  const question = related.questions[choice.q]!;
  let next: string[];
  if (current.has(key)) {
    if (!question.multiSelect) return selection;
    next = selection.chosen.filter(k => k !== key);
  } else {
    if (!isAvailable(related, choice, current)) return selection;
    next = [
      ...selection.chosen.filter(k => question.multiSelect || choiceOfKey(k).q !== choice.q),
      key,
    ];
  }
  const settled = settle(related, next);
  return { chosen: settled.chosen, cleared: settled.cleared, before: selection.chosen };
}

/**
 * Make several choices at once (a matrix cell chooses its row and its column),
 * each replacing its single-select question's answer. Choices are made in
 * order, so a later one may rely on an earlier one's requirement.
 */
export function chooseAll(
  related: RelatedOptions,
  selection: RelatedSelection,
  choices: readonly Choice[],
): RelatedSelection {
  let next: string[] = [...selection.chosen];
  for (const choice of choices) {
    const key = choiceKey(choice);
    if (next.includes(key)) continue;
    const question = related.questions[choice.q]!;
    const without = next.filter(k => question.multiSelect || choiceOfKey(k).q !== choice.q);
    if (!isAvailable(related, choice, new Set(without))) return selection;
    next = [...without, key];
  }
  const settled = settle(related, next);
  return { chosen: settled.chosen, cleared: settled.cleared, before: selection.chosen };
}

/** Undo the last change: the selection before it, with nothing cleared. */
export function undoLastChange(selection: RelatedSelection): RelatedSelection {
  if (!selection.before) return selection;
  return { chosen: selection.before, cleared: [] };
}

/** The choice a reference names, if any. */
export function choiceOfReference(related: RelatedOptions, reference: string): Choice | undefined {
  for (let q = 0; q < related.questions.length; q++) {
    const question = related.questions[q]!;
    for (let o = 0; o < question.options.length; o++) {
      if (choiceReference(question.header, question.options[o]!.label) === reference)
        return { q, o };
    }
  }
  return undefined;
}

/**
 * The questions to show: a question is shown when one of its options can be
 * chosen beside the current choices, when it holds a choice, or when the last
 * change cleared one of its choices (its "Cleared" note and Undo stay in
 * view). So a follow-up question appears once an earlier choice opens it, one
 * level at a time.
 */
export function visibleQuestions(related: RelatedOptions, selection: RelatedSelection): boolean[] {
  const chosen = new Set(selection.chosen);
  return related.questions.map(
    (question, q) =>
      question.options.some((_, o) => isAvailable(related, { q, o }, chosen)) ||
      selection.chosen.some(key => choiceOfKey(key).q === q) ||
      selection.cleared.some(cleared => cleared.choice.q === q),
  );
}

/** The response payload of a selection: the chosen labels per header, in the order offered. */
export function answersOf(
  related: RelatedOptions,
  selection: RelatedSelection,
): { answers: FeedbackAnswers } {
  const chosen = new Set(selection.chosen);
  const answers: FeedbackAnswers = {};
  related.questions.forEach((question, q) => {
    const labels = question.options
      .filter((_, o) => chosen.has(choiceKey({ q, o })))
      .map(option => option.label);
    if (labels.length > 0) answers[question.header] = labels;
  });
  return { answers };
}

// ---------------------------------------------------------------------------
// The matrix: two questions, every option of the second requiring the first.
// ---------------------------------------------------------------------------

/** Two questions drawn as a matrix: rows are `row`'s options, columns `column`'s. */
export interface MatrixPair {
  row: number;
  column: number;
}

/**
 * The pairs of questions that are drawn as a matrix: two single-select
 * questions in which every option of the second requires options of the first
 * (and only of the first). Each question is in at most one pair.
 */
export function matrixPairs(related: RelatedOptions): MatrixPair[] {
  const pairs: MatrixPair[] = [];
  const used = new Set<number>();
  related.questions.forEach((question, column) => {
    if (question.multiSelect || used.has(column)) return;
    const needs = related.requirements[column]!;
    const rows = new Set(needs.flatMap(choiceNeeds => choiceNeeds.map(need => need.q)));
    if (rows.size !== 1 || needs.some(choiceNeeds => choiceNeeds.length === 0)) return;
    const row = [...rows][0]!;
    if (row === column || used.has(row) || related.questions[row]!.multiSelect) return;
    used.add(row);
    used.add(column);
    pairs.push({ row, column });
  });
  return pairs;
}

/**
 * Whether a matrix of `columns` columns is drawn: never below
 * {@link MATRIX_MIN_WINDOW_WIDTH}, and only when its columns fit the form.
 */
export function matrixFits(formWidth: number, windowWidth: number, columns: number): boolean {
  if (windowWidth < MATRIX_MIN_WINDOW_WIDTH) return false;
  return formWidth >= MATRIX_ROW_HEADER_WIDTH + columns * MATRIX_MIN_COLUMN_WIDTH;
}

/**
 * Whether the cell `row option r` × `column option c` can be chosen beside
 * the other choices: the row option is available, and the column option
 * requires it.
 */
export function matrixCellAvailable(
  related: RelatedOptions,
  pair: MatrixPair,
  selection: RelatedSelection,
  r: number,
  c: number,
): boolean {
  const others = new Set(
    selection.chosen.filter(key => {
      const q = choiceOfKey(key).q;
      return q !== pair.row && q !== pair.column;
    }),
  );
  if (!isAvailable(related, { q: pair.row, o: r }, others)) return false;
  return related.requirements[pair.column]![c]!.some(need => need.q === pair.row && need.o === r);
}

export type MatrixKey = 'ArrowUp' | 'ArrowDown' | 'ArrowLeft' | 'ArrowRight';

/**
 * The cell an arrow key moves to from `[r, c]`: the nearest available cell in
 * that direction, along the same row or column, skipping cells that cannot be
 * chosen; the same cell when there is none.
 */
export function moveInMatrix(
  available: readonly (readonly boolean[])[],
  from: readonly [number, number],
  key: MatrixKey,
): [number, number] {
  const [dr, dc] =
    key === 'ArrowUp'
      ? [-1, 0]
      : key === 'ArrowDown'
        ? [1, 0]
        : key === 'ArrowLeft'
          ? [0, -1]
          : [0, 1];
  let [r, c] = from;
  for (;;) {
    r += dr;
    c += dc;
    if (r < 0 || r >= available.length || c < 0 || c >= (available[r]?.length ?? 0))
      return [from[0], from[1]];
    if (available[r]![c]) return [r, c];
  }
}
