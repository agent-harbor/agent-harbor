/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the Gemini `hNvQHb` conversation parser.
 *
 * No mocks: the parser is pure. The fixture reproduces the positional shape
 * of a live `hNvQHb` response (captured and reduced to the fields the parser
 * reads, plus surrounding nulls) with invented content.
 */

import { test, expect } from '@playwright/test';
import { parseGeminiConversationTurns } from '../../chat-history/gemini.js';
import { batchExecuteBody } from './chat-history-fixtures.js';
import { parseBatchExecuteResponse } from '../gemini/history-rpc.js';

const REPLY_1 = [
  'Both tools split the screen, but they differ in **how keys work**.',
  '',
  '## Shortcuts',
  '',
  '| Action | tmux | zellij |',
  '| :--- | :--- | :--- |',
  '| Split | `Prefix %` | `Ctrl p r` |',
  '',
  '```bash',
  'tmux new -s demo',
  '```',
  '',
  '* Prefix keys are classic.',
  '* Modes are discoverable.',
  '',
  'More at [the docs](https://www.google.com/search?q=https://example.org/docs).',
].join('\n');

/** One exchange in `hNvQHb` positional form. */
function exchange(opts: {
  responseId: string;
  prompt: string;
  uploads?: Array<[string, string]>;
  candidateId: string;
  markdown: string;
  citations?: unknown[];
  canvases?: unknown[];
  seconds: number;
}): unknown[] {
  const uploads = opts.uploads?.length
    ? [
        [
          null,
          null,
          null,
          null,
          opts.uploads.map(([name, mime]) => {
            const file: unknown[] = [
              null,
              3,
              name,
              null,
              null,
              'opaque',
              null,
              ['https://example.invalid/thumb'],
              1,
            ];
            file[11] = mime;
            return file;
          }),
        ],
      ]
    : null;
  const candidate: unknown[] = [opts.candidateId, [opts.markdown], [null, opts.citations ?? []]];
  candidate[30] = opts.canvases ?? null;
  candidate[37] = [['**Thinking** hidden reasoning']];
  const reply: unknown[] = [[candidate], null, null, opts.candidateId];
  reply[21] = '3.1 Pro';
  reply[31] = 'gemini-3.1-pro-preview';
  return [
    ['c_fixture', opts.responseId],
    null,
    [[opts.prompt, null, null, null, uploads], 3, null, 0, 'model-x', 0],
    reply,
    [opts.seconds, 500000000],
  ];
}

const citation = (text: string, start: number, url: string, title: string) => [
  [text, start, start + text.length, [[start, start + text.length]]],
  [1, true, 0.9],
  [[url, title, 'https://example.invalid/favicon', 'snippet', [[text]], '123', null, 9, null, 1]],
  'sp_1',
];

// Page 1 (newest first): the canvas exchange, then the first exchange. The
// exchanges are named apart from the page envelope, whose null slots would
// otherwise make every indexed exchange possibly null to the type checker.
const PAGE_EXCHANGES = [
  exchange({
    responseId: 'r_2',
    prompt: 'Summarize the attached notes\nin a canvas.',
    uploads: [['notes.txt', 'text/plain']],
    candidateId: 'rc_2',
    markdown:
      'Here it is.\n\n\nhttp://googleusercontent.com/immersive_entry_chip/0\n\n[cite_start]The notes favour modes. [cite: 3, 4]\n\nhttp://googleusercontent.com/image_generation_content/1',
    canvases: [
      [
        'c_fixture_summary.md',
        'uuid',
        'Notes Summary',
        null,
        '# Summary\n\nModes win.',
        null,
        null,
        null,
        null,
        'summary.md',
      ],
    ],
    seconds: 1790000100,
  }),
  exchange({
    responseId: 'r_1',
    prompt: 'Compare tmux and zellij.\nKeep it short.',
    candidateId: 'rc_1',
    markdown: REPLY_1,
    citations: [
      // Offsets drift from the Markdown source: the span is searched for.
      citation('they differ in **how keys work**.', 20, 'https://example.org/keys', 'Key handling'),
      citation(
        'Modes are discoverable.',
        3,
        'https://example.org/modes?utm_source=chatgpt.com',
        'Modes',
      ),
    ],
    seconds: 1790000000,
  }),
];
const PAGE = [PAGE_EXCHANGES, null, null];

test.describe('parseGeminiConversationTurns', () => {
  test('decodes a batchexecute body into ordered Markdown turns', () => {
    const payload = parseBatchExecuteResponse(batchExecuteBody('hNvQHb', PAGE), 'hNvQHb');
    const { turns, model } = parseGeminiConversationTurns([payload]);
    expect(model).toBe('gemini-3.1-pro-preview');
    expect(turns.map(t => t.role)).toEqual(['user', 'assistant', 'user', 'assistant']);
    expect(turns[0]).toEqual({
      role: 'user',
      content: 'Compare tmux and zellij.\nKeep it short.',
      timestamp: '2026-09-21T14:13:20.500Z',
      turnId: 'r_1',
    });
    expect(turns[2].content).toBe(
      'Summarize the attached notes\nin a canvas.\n\n*Attachment: notes.txt (text/plain)*',
    );
  });

  test('keeps Markdown structure and inserts citation markers after grounded spans', () => {
    const { turns } = parseGeminiConversationTurns([PAGE]);
    const reply = turns[1];
    expect(reply.model).toBe('gemini-3.1-pro-preview');
    expect(reply.turnId).toBe('rc_1');
    expect(reply.content).toContain(
      'they differ in **how keys work**.[\\[1\\]](https://example.org/keys)\n\n## Shortcuts',
    );
    expect(reply.content).toContain('| Split | `Prefix %` | `Ctrl p r` |');
    expect(reply.content).toContain('```bash\ntmux new -s demo\n```');
    expect(reply.content).toContain(
      '* Modes are discoverable.[\\[2\\]](https://example.org/modes)',
    );
    // Gemini's search-wrapped link is unwrapped to its target.
    expect(reply.content).toContain('[the docs](https://example.org/docs)');
    expect(
      reply.content.endsWith(
        '**Sources**\n\n1. [Key handling](https://example.org/keys)\n2. [Modes](https://example.org/modes)',
      ),
    ).toBe(true);
    expect(reply.citations).toEqual([
      {
        index: 1,
        url: 'https://example.org/keys',
        title: 'Key handling',
        citedText: 'they differ in **how keys work**.',
      },
      {
        index: 2,
        url: 'https://example.org/modes',
        title: 'Modes',
        citedText: 'Modes are discoverable.',
      },
    ]);
    // Reasoning is not part of the reply.
    expect(reply.content).not.toContain('hidden reasoning');
  });

  test('inlines canvases and turns file citations into numbered sources', () => {
    const { turns } = parseGeminiConversationTurns([PAGE]);
    const reply = turns[3];
    expect(reply.content).toContain(
      'Here it is.\n\n**Canvas: Notes Summary**\n\n# Summary\n\nModes win.',
    );
    expect(reply.content).toContain('The notes favour modes. \\[1\\]\\[2\\]');
    expect(reply.content).toContain('*[Gemini image generation content 1]*');
    expect(reply.content).not.toMatch(/googleusercontent|\[cite/);
    expect(reply.citations).toEqual([
      { index: 1, title: 'notes.txt, passage 3', kind: 'file' },
      { index: 2, title: 'notes.txt, passage 4', kind: 'file' },
    ]);
  });

  test('follows later pages (older exchanges) and tolerates junk', () => {
    const newer = [[PAGE_EXCHANGES[0]], 'token', null];
    const older = [[PAGE_EXCHANGES[1]], null, null];
    const { turns } = parseGeminiConversationTurns([newer, older, 'junk', null, [[null, 'x', []]]]);
    expect(turns.map(t => t.turnId)).toEqual(['r_1', 'rc_1', 'r_2', 'rc_2']);
    expect(parseGeminiConversationTurns([]).turns).toEqual([]);
    expect(parseGeminiConversationTurns([{ not: 'an array' }]).turns).toEqual([]);
  });
});
