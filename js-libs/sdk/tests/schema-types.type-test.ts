/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A COMPILE-TIME test. It has no runtime assertions and is not run by vitest;
 * it is checked by `tsc -p tsconfig.tests.json --noEmit` (`just test-sdk`).
 *
 * Every `@ts-expect-error` below is an assertion: `tsc` FAILS if the line it
 * marks compiles cleanly. So a regression that widened `result` back to `any`
 * or `unknown` — which is what silently reintroduces the free-text parse this
 * milestone removed — breaks the build rather than passing unnoticed.
 *
 * The property under test: reading a field a schema does not declare is a
 * compile error. That is the earliest possible moment to catch the mistake, and
 * the only one that costs nothing to run.
 */

import type { AskResponse, InferSchema, TaskSessionInfo } from '../src/index.js';

// --- The shape a reviewer's verdict declares -------------------------------

const verdictSchema = {
  type: 'object',
  required: ['verdict', 'findings'],
  properties: {
    verdict: { enum: ['clean', 'findings'] },
    findings: {
      type: 'array',
      items: {
        type: 'object',
        required: ['severity', 'summary'],
        properties: {
          severity: { enum: ['must-fix', 'should-fix', 'nit'] },
          summary: { type: 'string' },
        },
      },
    },
    reviewedAt: { type: 'string' },
  },
} as const;

type Verdict = InferSchema<typeof verdictSchema>;

declare const verdict: Verdict;

// Declared and required: reads, and reads at the declared type.
const asVerdict: 'clean' | 'findings' = verdict.verdict;
const firstSeverity: 'must-fix' | 'should-fix' | 'nit' | undefined = verdict.findings[0]?.severity;
const summary: string | undefined = verdict.findings[0]?.summary;

// Declared but NOT required: optional, so it cannot be read as a bare string.
const reviewedAt: string | undefined = verdict.reviewedAt;

// @ts-expect-error a field the schema does not declare is not readable
verdict.conclusion;

// @ts-expect-error nor is a plausible near-miss of a declared one
verdict.verdicts;

// @ts-expect-error nor is an undeclared field of a nested object
verdict.findings[0]?.location;

// @ts-expect-error `verdict` is an enum, not an arbitrary string
const wrongEnum: 'approved' = verdict.verdict;

// @ts-expect-error an optional field is not assignable to a required one
const requiredFromOptional: string = verdict.reviewedAt;

// --- The same guarantee through `spawnSession`'s return type ---------------

declare const session: TaskSessionInfo<Verdict>;

const verdictOrNothing: 'clean' | 'findings' | undefined = session.result?.verdict;

// @ts-expect-error a result is null until the session has submitted one
const alwaysThere: 'clean' | 'findings' = session.result.verdict;

// --- And through `ask`'s -----------------------------------------------------

const triageSchema = {
  type: 'object',
  required: ['category', 'confidence'],
  properties: {
    category: { enum: ['flake', 'regression', 'infra'] },
    confidence: { type: 'number' },
  },
} as const;

declare const triage: AskResponse<InferSchema<typeof triageSchema>>;

const category: 'flake' | 'regression' | 'infra' | undefined = triage.results[0]?.value?.category;
const confidence: number | undefined = triage.results[0]?.value?.confidence;

// @ts-expect-error `severity` belongs to the verdict schema, not this one
triage.results[0]?.value?.severity;

// --- Scalar and array schemas infer too -------------------------------------

type Names = InferSchema<{ type: 'array'; items: { type: 'string' } }>;
const names: Names = ['a', 'b'];
// @ts-expect-error a string array does not hold numbers
const badNames: Names = [1];

type Count = InferSchema<{ type: 'integer' }>;
const count: Count = 3;
// @ts-expect-error an integer schema does not describe a string
const badCount: Count = 'three';

// Keep every binding used so `noUnusedLocals` does not mask a failure by
// reporting the wrong error on these lines.
export const _used = [
  asVerdict,
  firstSeverity,
  summary,
  reviewedAt,
  wrongEnum,
  requiredFromOptional,
  verdictOrNothing,
  alwaysThere,
  category,
  confidence,
  names,
  badNames,
  count,
  badCount,
];
