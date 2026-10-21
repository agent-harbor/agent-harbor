/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import { extractFencedPrompt, renderTemplate, unresolvedPlaceholders } from '../src/template.js';
import { quoteArg } from '../src/index.js';

describe('extractFencedPrompt', () => {
  const doc = [
    '# Some Workflow',
    '',
    '## Overview',
    '',
    'Not the prompt.',
    '',
    '## Prompt',
    '',
    '```',
    'You are working in ${workspace}.',
    'Plan file: ${milestone_file_path}',
    '```',
    '',
    '## Variables',
    '',
    'Documented separately.',
  ].join('\n');

  it('returns only the fenced body under ## Prompt', () => {
    expect(extractFencedPrompt(doc)).toBe(
      'You are working in ${workspace}.\nPlan file: ${milestone_file_path}',
    );
  });

  it('returns null when there is no prompt section', () => {
    expect(extractFencedPrompt('# Doc\n\nNo prompt here.\n')).toBeNull();
  });

  it('returns null when the prompt section has no fence', () => {
    expect(extractFencedPrompt('## Prompt\n\nJust prose.\n\n## Next\n')).toBeNull();
  });
});

describe('renderTemplate', () => {
  it('substitutes both placeholder spellings', () => {
    const out = renderTemplate('{{PROJECT_DESCRIPTION}} in ${workspace}', {
      PROJECT_DESCRIPTION: 'Build a task app',
      workspace: '/repo',
    });
    expect(out).toBe('Build a task app in /repo');
  });

  it('leaves an unknown placeholder visible rather than blanking it', () => {
    const out = renderTemplate('{{KNOWN}} {{UNKNOWN}}', { KNOWN: 'ok' });
    expect(out).toBe('ok {{UNKNOWN}}');
    expect(unresolvedPlaceholders(out)).toEqual(['UNKNOWN']);
  });

  it('substitutes every occurrence', () => {
    expect(renderTemplate('${a}/${a}', { a: 'x' })).toBe('x/x');
  });

  it('does not re-expand substituted text', () => {
    expect(renderTemplate('{{A}}', { A: '{{B}}', B: 'nope' })).toBe('{{B}}');
  });
});

describe('quoteArg', () => {
  it('leaves simple tokens bare', () => {
    expect(quoteArg('--deep')).toBe('--deep');
    expect(quoteArg('--output-dir=specs/Public')).toBe('--output-dir=specs/Public');
  });

  it('quotes whitespace and escapes quotes and backslashes', () => {
    expect(quoteArg('Build a task app')).toBe('"Build a task app"');
    expect(quoteArg('a "quoted" goal')).toBe('"a \\"quoted\\" goal"');
    expect(quoteArg('C:\\plans\\p.org')).toBe('"C:\\\\plans\\\\p.org"');
  });

  it('escapes newlines so a multi-line argument stays on the directive line', () => {
    const quoted = quoteArg('## Parameters\n\n- one');
    expect(quoted).toBe('"## Parameters\\n\\n- one"');
    expect(quoted).not.toContain('\n');
  });

  it('quotes the empty string so it survives as an argument', () => {
    expect(quoteArg('')).toBe('""');
  });
});
