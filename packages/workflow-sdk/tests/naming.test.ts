/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * These mirror the Rust unit tests the same rules were specified by, so the
 * port is checked against the original expectations rather than against
 * itself.
 */

import { describe, expect, it } from 'vitest';
import {
  MILESTONES_SUFFIX,
  collisionCandidates,
  deriveProjectName,
  inferOutputFilename,
  kebabStemFromGoal,
} from '../src/naming.js';

describe('deriveProjectName', () => {
  it('takes the first three substantive words', () => {
    expect(deriveProjectName('Build me a project management tool')).toBe('project-management-tool');
    expect(deriveProjectName('A task management application')).toBe('task-management-application');
    expect(deriveProjectName('Create an e-commerce platform with AI recommendations')).toBe(
      'e-commerce-platform-ai',
    );
  });

  it('falls back to `project` for an empty description', () => {
    expect(deriveProjectName('')).toBe('project');
    expect(deriveProjectName('the a an')).toBe('project');
  });
});

describe('kebabStemFromGoal', () => {
  const VERB_PREFIXES = ['add', 'implement', 'introduce', 'build', 'plan', 'design'];

  it('strips a leading verb phrase, case-insensitively', () => {
    const cases: Array<[string, string]> = [
      ['Implement per-tenant Postgres sharding for billing', 'per-tenant'],
      ['Add support for OAuth login flow', 'support'],
      ['Introduce a new metric for the planner', 'new'],
      ['Build the cross-platform installer', 'cross-platform'],
      ['Plan the storage migration', 'storage'],
      ['Design a feature toggle subsystem', 'feature'],
      ['IMPLEMENT the billing rewrite', 'billing'],
    ];

    for (const [goal, expectedFirstSegment] of cases) {
      const stem = kebabStemFromGoal(goal);
      expect(stem.startsWith(expectedFirstSegment), `${goal} -> ${stem}`).toBe(true);
      for (const verb of VERB_PREFIXES) {
        expect(stem.startsWith(`${verb}-`), `${stem} still starts with ${verb}`).toBe(false);
      }
    }
  });

  it('drops stopwords', () => {
    expect(kebabStemFromGoal('Add support for the OAuth login flow')).toBe(
      'support-oauth-login-flow',
    );
  });

  it('takes at most seven substantive words', () => {
    const stem = kebabStemFromGoal('alpha beta gamma delta epsilon zeta eta theta iota');
    expect(stem.split('-')).toHaveLength(7);
  });

  it('truncates at 60 characters without leaving a trailing hyphen', () => {
    const goal =
      'Implement the multi-tenant zero-downtime cross-region replication subsystem ' +
      'with conflict resolution and automatic failover orchestration';
    const stem = kebabStemFromGoal(goal);
    expect(stem.length).toBeLessThanOrEqual(60);
    expect(stem.endsWith('-')).toBe(false);
  });

  it('keeps hyphenated compounds intact', () => {
    expect(kebabStemFromGoal('Add per-tenant sharding')).toBe('per-tenant-sharding');
  });

  it('drops punctuation without splitting the word', () => {
    expect(kebabStemFromGoal('Add "Postgres" sharding')).toBe('postgres-sharding');
  });

  it('returns empty for an empty goal', () => {
    expect(kebabStemFromGoal('')).toBe('');
    expect(kebabStemFromGoal('   ')).toBe('');
  });
});

describe('inferOutputFilename', () => {
  it('appends the milestones suffix', () => {
    const name = inferOutputFilename('Add foo bar baz to the planner backlog');
    expect(name).toBe(`foo-bar-baz-planner-backlog${MILESTONES_SUFFIX}`);
  });

  it('falls back to `plan` when nothing substantive survives', () => {
    expect(inferOutputFilename('the')).toBe(`plan${MILESTONES_SUFFIX}`);
    expect(inferOutputFilename('')).toBe(`plan${MILESTONES_SUFFIX}`);
  });
});

describe('collisionCandidates', () => {
  it('yields the inferred name first, then numbered variants', () => {
    const it = collisionCandidates('Add sharding');
    expect(it.next().value).toBe(`sharding${MILESTONES_SUFFIX}`);
    expect(it.next().value).toBe(`sharding-2${MILESTONES_SUFFIX}`);
    expect(it.next().value).toBe(`sharding-3${MILESTONES_SUFFIX}`);
  });

  it('is bounded rather than infinite', () => {
    const names = [...collisionCandidates('Add sharding')];
    expect(names).toHaveLength(999);
    expect(names.at(-1)).toBe(`sharding-999${MILESTONES_SUFFIX}`);
  });
});
