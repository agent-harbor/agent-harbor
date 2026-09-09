/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The review harness prompt must not begin with `---`.
 *
 * This is an argv property, not a formatting preference. A loop's prompt
 * travels to the agent as a POSITIONAL argument, so a prompt whose first line
 * is `---` is an argument starting with `--`: every agent launcher rejects it
 * at parse time and the reviewer session dies before it speaks to a model.
 * `Shared-Review-Harness.md` carries YAML front matter for the docs tooling,
 * so `renderReviewHarness` has to strip it - see the comment on that function.
 *
 * The BOM case is the reason `stripLeadingFrontMatter` is exported separately.
 * `renderReviewHarness` reads one fixed asset off disk and that asset has no
 * BOM, so a test driving only the public function can never reach the branch.
 * The BOM is written into the pattern as `\uFEFF` rather than as the character
 * itself precisely because a literal U+FEFF is invisible in every editor and
 * diff; these cases are what would catch its accidental deletion.
 */

import { describe, expect, it } from 'vitest';
import { renderReviewHarness, stripLeadingFrontMatter } from '../loops/utils.js';

const BOM = '\uFEFF';

const FRONT_MATTER = ['---', 'title: Shared Review Harness', 'status: Draft', '---'].join('\n');

describe('stripLeadingFrontMatter', () => {
  it('drops a leading front-matter block', () => {
    expect(stripLeadingFrontMatter(`${FRONT_MATTER}\nBody line.\n`)).toBe('Body line.\n');
  });

  it('drops it when the document opens with a UTF-8 BOM', () => {
    // The branch `renderReviewHarness` cannot reach on its own. Without the
    // optional BOM in the pattern the block survives and the prompt starts
    // with `---`, which is the argv failure this whole path exists to prevent.
    expect(stripLeadingFrontMatter(`${BOM}${FRONT_MATTER}\nBody line.\n`)).toBe('Body line.\n');
  });

  it('drops it when the document uses CRLF line endings', () => {
    const crlf = `${FRONT_MATTER.replace(/\n/g, '\r\n')}\r\nBody line.\r\n`;
    expect(stripLeadingFrontMatter(crlf)).toBe('Body line.\r\n');
  });

  it('leaves a document that has no front matter untouched', () => {
    const doc = 'Body line.\n\nMore body.\n';
    expect(stripLeadingFrontMatter(doc)).toBe(doc);
  });

  it('does not eat a horizontal rule that appears later in the document', () => {
    // `---` further down is ordinary Markdown. Only a block the document OPENS
    // with is metadata, so anchoring the pattern at the start is load-bearing.
    const doc = 'Body line.\n\n---\n\nMore body.\n';
    expect(stripLeadingFrontMatter(doc)).toBe(doc);
  });
});

describe('renderReviewHarness', () => {
  const rendered = renderReviewHarness('/tmp/review-output.md', 'Your lens is correctness.');

  it('never produces a prompt that argv would read as a flag', () => {
    expect(rendered.startsWith('-')).toBe(false);
  });

  it('does not leak the asset front matter into the prompt', () => {
    // Asserted on the metadata KEYS rather than on the rendered text as a
    // whole, so editing the harness prose does not churn this test.
    for (const key of ['title:', 'status:', 'last_updated:']) {
      expect(rendered.split('\n', 1)[0]).not.toContain(key);
    }
    expect(rendered).not.toMatch(/^---/);
  });

  it('appends the role prompt after the shared harness body', () => {
    expect(rendered.endsWith('Your lens is correctness.')).toBe(true);
    expect(rendered.indexOf('Your lens is correctness.')).toBeGreaterThan(0);
  });
});
