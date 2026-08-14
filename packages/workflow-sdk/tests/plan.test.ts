/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Mirrors the Rust unit tests for `parse_iteration_mode`,
 * `validate_milestones_output` and `generate_master_file`.
 */

import { describe, expect, it } from 'vitest';
import {
  PLAN_EDITOR_HINT,
  capitalizeFirst,
  formatIterationMode,
  formatPlanEditorHint,
  generateMasterFile,
  parseIterationMode,
  processPlanTemplate,
  stripCodeFences,
  validateMilestonesOutput,
} from '../src/plan.js';

describe('parseIterationMode', () => {
  it('defaults to auto when the flag is absent (decision D5)', () => {
    expect(parseIterationMode(undefined)).toEqual({ kind: 'auto' });
  });

  it('accepts auto in any case, with surrounding space', () => {
    expect(parseIterationMode('auto')).toEqual({ kind: 'auto' });
    expect(parseIterationMode('  AUTO  ')).toEqual({ kind: 'auto' });
  });

  it('treats 1 as the single-pass surface', () => {
    expect(parseIterationMode('1')).toEqual({ kind: 'single' });
  });

  it('treats N >= 2 as a fixed cycle count', () => {
    expect(parseIterationMode('2')).toEqual({ kind: 'fixed', count: 2 });
    expect(parseIterationMode('7')).toEqual({ kind: 'fixed', count: 7 });
  });

  it('rejects 0 rather than reading it as "no iterations"', () => {
    expect(() => parseIterationMode('0')).toThrow(/must be >= 1/);
  });

  it('rejects anything else', () => {
    expect(() => parseIterationMode('many')).toThrow(/expected '1', 'auto'/);
    expect(() => parseIterationMode('-1')).toThrow(/expected '1', 'auto'/);
    expect(() => parseIterationMode('2.5')).toThrow(/expected '1', 'auto'/);
  });
});

describe('formatIterationMode', () => {
  it('renders the mode the dry-run summary reports', () => {
    expect(formatIterationMode({ kind: 'auto' })).toBe('Auto');
    expect(formatIterationMode({ kind: 'single' })).toBe('Single');
    expect(formatIterationMode({ kind: 'fixed', count: 3 })).toBe('Fixed(3)');
  });
});

describe('stripCodeFences', () => {
  it('removes an org fence a model wrapped the file in', () => {
    expect(stripCodeFences('```org\n#+TITLE: X\n```')).toBe('#+TITLE: X');
    expect(stripCodeFences('```\n#+TITLE: X\n```')).toBe('#+TITLE: X');
  });

  it('leaves unfenced content untouched', () => {
    expect(stripCodeFences('#+TITLE: X\n')).toBe('#+TITLE: X\n');
  });

  it('does not strip a fence that only appears mid-document', () => {
    const body = '#+TITLE: X\n\n#+BEGIN_SRC\n```\n#+END_SRC\n';
    expect(stripCodeFences(body)).toBe(body);
  });
});

describe('validateMilestonesOutput', () => {
  const COMPLETE = [
    '#+TITLE: Demo',
    '* Document',
    '* Milestones',
    '** M0: Bootstrap',
    '*** Deliverables',
    '*** Verification',
  ].join('\n');

  it('accepts a structurally complete file', () => {
    expect(validateMilestonesOutput(COMPLETE)).toEqual([]);
  });

  it('accepts a complete file that arrived fenced', () => {
    expect(validateMilestonesOutput('```org\n' + COMPLETE + '\n```')).toEqual([]);
  });

  it('names every missing section', () => {
    expect(validateMilestonesOutput('nothing here')).toEqual([
      'Missing #+TITLE header',
      'Missing * Document section',
      'Missing * Milestones section',
      'Missing ** M0: milestone entry',
      'Missing *** Deliverables subsection',
      'Missing *** Verification subsection',
    ]);
  });

  it('reports only what is actually missing', () => {
    const withoutVerification = COMPLETE.replace('*** Verification', '');
    expect(validateMilestonesOutput(withoutVerification)).toEqual([
      'Missing *** Verification subsection',
    ]);
  });
});

describe('generateMasterFile', () => {
  it('links every track and records the track count', () => {
    const master = generateMasterFile(
      [
        { track: 'backend', filename: 'backend.milestones.org' },
        { track: 'frontend', filename: 'frontend.milestones.org' },
      ],
      '2026-08-14',
    );
    expect(master).toContain('#+TITLE: Master Milestone Plan');
    expect(master).toContain(':last_updated: 2026-08-14');
    expect(master).toContain('2 tracks');
    expect(master).toContain('** Backend Track');
    expect(master).toContain('[[file:backend.milestones.org][backend.milestones.org]]');
    expect(master).toContain('** Frontend Track');
  });

  it('capitalizes only the first character', () => {
    expect(capitalizeFirst('infrastructure')).toBe('Infrastructure');
    expect(capitalizeFirst('')).toBe('');
    expect(capitalizeFirst('aPI')).toBe('API');
  });
});

describe('the editor hint', () => {
  it('fills the inferred path and iteration mode', () => {
    const hint = formatPlanEditorHint('specs/Public/x.milestones.org', '3');
    expect(hint).toContain('# Output goes to:   specs/Public/x.milestones.org');
    expect(hint).toContain('# Iterations:       3');
  });

  it('falls back to the placeholders the spec documents', () => {
    const hint = formatPlanEditorHint(undefined, undefined);
    expect(hint).toContain('<inferred from goal>');
    expect(hint).toContain('# Iterations:       auto');
  });

  it('strips itself back out of what the editor saved', () => {
    const hint = formatPlanEditorHint(undefined, undefined);
    const saved = `Add per-tenant sharding\n${hint}`;
    expect(processPlanTemplate(saved, hint).trim()).toBe('Add per-tenant sharding');
  });

  it('keeps a # line that belongs to the goal', () => {
    const hint = formatPlanEditorHint(undefined, undefined);
    const saved = `Add support for # tags\n${hint}`;
    expect(processPlanTemplate(saved, hint).trim()).toBe('Add support for # tags');
  });

  it('normalises CRLF so a Windows editor does not defeat the strip', () => {
    expect(processPlanTemplate('a\r\nb', PLAN_EDITOR_HINT)).toBe('a\nb');
  });
});
