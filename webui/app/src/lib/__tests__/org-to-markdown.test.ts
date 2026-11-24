/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An issue file's org text as Markdown for the safe renderer
 * (specs/Workspace-Index.md, WSIX-AREQ4: "an issue's org text rendered"),
 * over the structure of ah-lib/specs/Issue-Files.md § Document Structure and a
 * real issue file from the generated stand-in.
 */

import { describe, expect, it } from 'vitest';

import { orgInlineText, orgToMarkdown, plainProse, prepareProse } from '../org-to-markdown';
import { AGENT_HARBOR_INDEX } from '../../stories/fixtures/workspace-index';

const ISSUE = `#+TITLE: A reviewer exits =nonzero= and the run waits

* Issue
  :PROPERTIES:
  :status: open
  :recorded: 2026-09-26
  :area: \`crates/ah-cli/src/review.rs\`
  :END:

* Observed

  The launcher waited; see [[https://example.com/run][the run]] and ~ah review~.

  \`\`\`
  * not a heading
  \`\`\`

** Detail
  #+BEGIN_SRC sh
  ah review --json
  #+END_SRC
`;

describe('orgToMarkdown', () => {
  it('renders the title, headings, drawer, links and code', () => {
    const md = orgToMarkdown(ISSUE);
    expect(md).toMatch(/^# A reviewer exits `nonzero` and the run waits/);
    expect(md).toContain('## Issue');
    expect(md).toContain('- **status:** open');
    expect(md).toContain('- **recorded:** 2026-09-26');
    expect(md).not.toContain('| Property | Value |');
    expect(md).toContain('## Observed');
    expect(md).toContain('[the run](https://example.com/run)');
    expect(md).toContain('`ah review`');
    expect(md).toContain('### Detail');
    expect(md).toContain('```sh\nah review --json\n```');
  });

  it('keeps a heading-looking line inside a fence as code', () => {
    const md = orgToMarkdown(ISSUE);
    expect(md).toContain('```\n* not a heading\n```');
    expect(md).not.toContain('## not a heading');
  });

  it('drops the title when the page shows it already', () => {
    expect(orgToMarkdown(ISSUE, { title: false })).not.toContain('# A reviewer');
  });

  it('dedents section bodies so indented org text is not a Markdown code block', () => {
    const md = orgToMarkdown(ISSUE);
    expect(md).toContain('\nThe launcher waited;');
  });

  it('renders every sampled real issue with its sections as headings', () => {
    for (const issue of AGENT_HARBOR_INDEX.issues) {
      const md = orgToMarkdown(issue.text, { title: false });
      expect(md).toContain('## Issue');
      expect(md).not.toContain(':PROPERTIES:');
    }
  });
});

describe('prepareProse', () => {
  it('joins hard-wrapped paragraphs and list continuations, and keeps blocks', () => {
    const md =
      'One line\nwraps here.\n\n- item one\n  continues\n- item two\n\n```\na\nb\n```\n| x |\n| y |';
    expect(prepareProse(md)).toBe(
      'One line wraps here.\n\n- item one continues\n- item two\n\n```\na\nb\n```\n| x |\n| y |',
    );
  });

  it('keeps web links and turns relative spec links into their text', () => {
    expect(prepareProse('See [Spec](Other.md#x) and [site](https://example.com).')).toBe(
      'See Spec and [site](https://example.com).',
    );
  });

  it('previews a card as plain text', () => {
    expect(plainProse('A **bold** `code` and [link](Spec.md).\n- item\nwraps')).toBe(
      'A bold code and link. item wraps',
    );
  });

  it('wsi_16_an_area_line_shows_no_org_markers', () => {
    expect(
      orgInlineText(
        '=crates/ah-voice/src/correction.rs=; crates/ah-cli/src/agent/start.rs (its call with =cfg!(unix)=)',
      ),
    ).toBe(
      'crates/ah-voice/src/correction.rs; crates/ah-cli/src/agent/start.rs (its call with cfg!(unix))',
    );
    expect(orgInlineText('the ~ah session list~ id')).toBe('the ah session list id');
  });
});
