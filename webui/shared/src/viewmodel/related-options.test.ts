/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's mirror of the related-options rules, against the server's own
 * test vectors (crates/ah-rest-api-contract/tests/fixtures/related_options_vectors.json),
 * then the form's state: clearing with Undo, revealing, the matrix. No mocks:
 * the vectors are plain data and every function here is pure.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import type { FeedbackQuestion } from '@agent-harbor/rest-client';

import {
  EMPTY_SELECTION,
  answersOf,
  checkAnswers,
  choiceKey,
  choiceOfReference,
  chooseAll,
  isAvailable,
  matrixCellAvailable,
  matrixFits,
  matrixPairs,
  moveInMatrix,
  referenceOf,
  resolveRelatedOptions,
  toggleChoice,
  undoLastChange,
  visibleQuestions,
  type RelatedOptions,
} from './related-options.js';

interface Vector {
  name: string;
  questions: FeedbackQuestion[];
  resolveError?: string;
  availability?: { chosen: string[]; available: string[] }[];
  responses?: { answers: unknown; ok?: true; error?: string }[];
}

const vectors = JSON.parse(
  readFileSync(
    fileURLToPath(
      new URL(
        '../../../../crates/ah-rest-api-contract/tests/fixtures/related_options_vectors.json',
        import.meta.url,
      ),
    ),
    'utf8',
  ),
) as { requests: Vector[] };

function resolved(questions: FeedbackQuestion[]): RelatedOptions {
  const result = resolveRelatedOptions(questions);
  if (!result.ok) throw new Error(result.error);
  return result.related;
}

describe('the shared vectors', () => {
  for (const vector of vectors.requests) {
    it(vector.name, () => {
      const result = resolveRelatedOptions(vector.questions);
      if (vector.resolveError !== undefined) {
        expect(result).toEqual({ ok: false, error: vector.resolveError });
        return;
      }
      if (!result.ok) throw new Error(result.error);
      const related = result.related;
      for (const availability of vector.availability ?? []) {
        const chosen = new Set(
          availability.chosen.map(reference => choiceKey(choiceOfReference(related, reference)!)),
        );
        const available: string[] = [];
        related.questions.forEach((question, q) =>
          question.options.forEach((_, o) => {
            if (isAvailable(related, { q, o }, chosen))
              available.push(referenceOf(related, { q, o }));
          }),
        );
        expect(available).toEqual(availability.available);
      }
      for (const response of vector.responses ?? []) {
        expect(checkAnswers(related, { answers: response.answers })).toBe(response.error ?? null);
      }
    });
  }
});

const SCOPE_STORE: FeedbackQuestion[] = vectors.requests[0]!.questions;

describe('the form state', () => {
  const related = resolved(SCOPE_STORE);
  const choose = (selection = EMPTY_SELECTION, reference: string) =>
    toggleChoice(related, selection, choiceOfReference(related, reference)!);

  it('does nothing when an unavailable option is chosen', () => {
    expect(choose(EMPTY_SELECTION, 'Store: On the hub')).toBe(EMPTY_SELECTION);
  });

  it('clears a choice whose requirement stops holding, and Undo restores it', () => {
    const perRun = choose(EMPTY_SELECTION, 'Scope: Per run');
    const stored = choose(perRun, 'Store: In the RunSpec');
    const changed = choose(stored, 'Scope: Fleet-wide');
    expect(answersOf(related, changed)).toEqual({ answers: { Scope: ['Fleet-wide'] } });
    expect(changed.cleared).toEqual([
      { choice: choiceOfReference(related, 'Store: In the RunSpec'), needs: 'Scope: Per run' },
    ]);
    expect(answersOf(related, undoLastChange(changed))).toEqual({
      answers: { Scope: ['Per run'], Store: ['In the RunSpec'] },
    });
    // The note lasts until the next change.
    expect(choose(changed, 'Store: On the hub').cleared).toEqual([]);
  });

  it('reveals a follow-up question one level at a time', () => {
    const chain = resolved(vectors.requests[2]!.questions);
    expect(visibleQuestions(chain, EMPTY_SELECTION)).toEqual([true, false, false]);
    const yes = toggleChoice(chain, EMPTY_SELECTION, { q: 0, o: 0 });
    expect(visibleQuestions(chain, yes)).toEqual([true, true, false]);
    const deep = toggleChoice(chain, yes, { q: 1, o: 0 });
    expect(visibleQuestions(chain, deep)).toEqual([true, true, true]);
  });

  it('draws two questions as a matrix whose cells name both answers', () => {
    expect(matrixPairs(related)).toEqual([{ row: 0, column: 1 }]);
    const pair = matrixPairs(related)[0]!;
    const cells = [0, 1].map(r =>
      [0, 1].map(c => matrixCellAvailable(related, pair, EMPTY_SELECTION, r, c)),
    );
    expect(cells).toEqual([
      [true, false],
      [false, true],
    ]);
    const chosen = chooseAll(related, EMPTY_SELECTION, [
      { q: 0, o: 1 },
      { q: 1, o: 1 },
    ]);
    expect(answersOf(related, chosen)).toEqual({
      answers: { Scope: ['Fleet-wide'], Store: ['On the hub'] },
    });
  });

  it('never draws a matrix with a multi-select question', () => {
    expect(matrixPairs(resolved(vectors.requests[1]!.questions))).toEqual([]);
  });

  it('draws the matrix only when it fits, and never below 600 px', () => {
    expect(matrixFits(800, 1280, 2)).toBe(true);
    expect(matrixFits(380, 1280, 2)).toBe(false);
    expect(matrixFits(800, 599, 2)).toBe(false);
  });

  it('moves between cells with the arrow keys, skipping the ones that cannot be chosen', () => {
    const available = [
      [true, false, true],
      [false, true, false],
    ];
    expect(moveInMatrix(available, [0, 0], 'ArrowRight')).toEqual([0, 2]);
    expect(moveInMatrix(available, [0, 2], 'ArrowRight')).toEqual([0, 2]);
    expect(moveInMatrix(available, [0, 0], 'ArrowDown')).toEqual([0, 0]);
    expect(moveInMatrix(available, [1, 1], 'ArrowUp')).toEqual([1, 1]);
    expect(moveInMatrix(available, [0, 2], 'ArrowLeft')).toEqual([0, 0]);
  });
});
