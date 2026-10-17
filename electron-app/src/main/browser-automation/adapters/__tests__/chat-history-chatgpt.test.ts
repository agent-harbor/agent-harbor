/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the ChatGPT conversation normalizer.
 *
 * No mocks: the normalizer is pure. The fixture follows the shape of a live
 * `/backend-api/conversation/{id}` response (message tree, private-use
 * citation markers, `content_references`) with invented content.
 */

import { test, expect } from '@playwright/test';
import { parseChatGptConversation, stripChatGptMarkers } from '../../chat-history/chatgpt.js';

const CITE = (...refs: string[]) => `cite${refs.join('')}`;
const FILECITE = 'fileciteturn0file0L3-L9';
const ENTITY = 'entity["software","Zellij"]';

const REPLY = [
  `Pools are chosen by priority. ${CITE('turn0search2', 'turn0search5')}`,
  '',
  `Use labels for a fast lane ${CITE('turn0search5')} and see ${'urlRunner docshttps://example.org/runners'}.`,
  '',
  `Your notes agree ${FILECITE}, and ${ENTITY} works too.【message_idx†source】`,
  '',
  '```yaml',
  'runs-on: [linux, fast]',
  '```',
  'memohidden ',
].join('\n');

function message(
  id: string,
  role: string,
  content: Record<string, unknown>,
  extra: Record<string, unknown> = {},
): Record<string, unknown> {
  return {
    id,
    author: { role },
    content,
    create_time: 1790000000 + Number(id.replace(/\D/g, '') || 0),
    recipient: 'all',
    metadata: {},
    ...extra,
  };
}

const MAPPING_MESSAGES: Array<[string, string | null, Record<string, unknown>]> = [
  [
    'm1',
    null,
    message(
      'm1',
      'system',
      { content_type: 'text', parts: [''] },
      { metadata: { is_visually_hidden_from_conversation: true } },
    ),
  ],
  [
    'm2',
    'm1',
    message(
      'm2',
      'user',
      {
        content_type: 'multimodal_text',
        parts: [
          { content_type: 'image_asset_pointer', asset_pointer: 'file-service://file-1' },
          'How do I prioritize CI?\nShort answer.',
        ],
      },
      {
        metadata: {
          attachments: [
            { id: 'file-1', name: 'board.png', mime_type: 'image/png' },
            { id: 'file-2', name: 'notes.md', mime_type: 'text/markdown', size: 2048 },
          ],
        },
      },
    ),
  ],
  [
    'm3',
    'm2',
    message('m3', 'assistant', {
      content_type: 'thoughts',
      thoughts: [{ content: 'secret plan' }],
    }),
  ],
  [
    'm4',
    'm3',
    message(
      'm4',
      'assistant',
      { content_type: 'text', parts: [''] },
      { recipient: 'web.run', metadata: { search_queries: [{ q: 'garm pool priority' }] } },
    ),
  ],
  [
    'm5',
    'm4',
    message(
      'm5',
      'tool',
      { content_type: 'text', parts: ['search results…'] },
      { author: { role: 'tool', name: 'web.run' } },
    ),
  ],
  [
    'm6',
    'm5',
    message(
      'm6',
      'assistant',
      { content_type: 'code', language: 'unknown', text: 'bash -lc ls' },
      { recipient: 'container.exec' },
    ),
  ],
  [
    'm7',
    'm6',
    message(
      'm7',
      'assistant',
      { content_type: 'text', parts: [REPLY] },
      {
        metadata: {
          model_slug: 'gpt-5-thinking',
          content_references: [
            {
              matched_text: CITE('turn0search2', 'turn0search5'),
              start_idx: 30,
              type: 'grouped_webpages',
              items: [
                {
                  title: 'Pools and scaling',
                  url: 'https://example.org/pools?utm_source=chatgpt.com',
                  supporting_websites: [
                    {
                      title: 'Releases',
                      url: 'https://example.org/releases?utm_source=chatgpt.com',
                    },
                  ],
                },
              ],
              alt: '([Example](https://example.org/pools))',
            },
            {
              matched_text: CITE('turn0search5'),
              start_idx: 80,
              type: 'grouped_webpages',
              items: [
                { title: 'Releases', url: 'https://example.org/releases?utm_source=chatgpt.com' },
              ],
            },
            {
              matched_text: 'urlRunner docshttps://example.org/runners',
              start_idx: 110,
              type: 'url',
              title: 'Runner docs',
              item: {
                title: 'Runner docs',
                url: 'https://example.org/runners?utm_source=chatgpt.com',
              },
            },
            { matched_text: FILECITE, start_idx: 160, type: 'file', name: 'notes.md' },
            { matched_text: 'memohidden', start_idx: 300, type: 'hidden' },
            {
              matched_text: ' ',
              start_idx: 400,
              type: 'sources_footnote',
              sources: [
                { title: 'Labels guide', url: 'https://example.org/labels?utm_source=chatgpt.com' },
              ],
            },
          ],
        },
      },
    ),
  ],
  // An abandoned branch: a regenerated reply the user did not keep.
  ['m8', 'm2', message('m8', 'assistant', { content_type: 'text', parts: ['Old answer'] })],
  ['m9', 'm7', message('m9', 'user', { content_type: 'text', parts: ['Put it in a canvas.'] })],
  [
    'm10',
    'm9',
    message(
      'm10',
      'assistant',
      {
        content_type: 'code',
        text: JSON.stringify({
          name: 'ci_plan',
          type: 'code/python',
          content: 'print("fast lane")',
        }),
      },
      { recipient: 'canmore.create_textdoc' },
    ),
  ],
  [
    'm11',
    'm10',
    message('m11', 'tool', {
      content_type: 'multimodal_text',
      parts: [
        {
          content_type: 'image_asset_pointer',
          metadata: { dalle: { prompt: 'a fast lane diagram' } },
        },
      ],
    }),
  ],
  [
    'm12',
    'm11',
    message(
      'm12',
      'assistant',
      { content_type: 'text', parts: ['Done.'] },
      { metadata: { model_slug: 'gpt-5' } },
    ),
  ],
];

const CONVERSATION = {
  title: 'CI priority',
  create_time: 1790000000,
  update_time: 1790000500,
  current_node: 'm12',
  default_model_slug: 'gpt-5',
  mapping: Object.fromEntries(
    MAPPING_MESSAGES.map(([id, parent, msg]) => [id, { id, parent, children: [], message: msg }]),
  ),
};

test.describe('parseChatGptConversation', () => {
  const { turns, model } = parseChatGptConversation(CONVERSATION);

  test('follows the current branch and merges one reply into one turn', () => {
    expect(model).toBe('gpt-5');
    expect(turns.map(t => [t.role, t.turnId])).toEqual([
      ['user', 'm2'],
      ['assistant', 'm7'],
      ['user', 'm9'],
      ['assistant', 'm12'],
    ]);
    expect(turns.map(t => t.content).join('\n')).not.toContain('Old answer');
    expect(turns.map(t => t.content).join('\n')).not.toContain('secret plan');
    expect(turns[1].model).toBe('gpt-5-thinking');
    expect(turns[0].timestamp).toBe(new Date(1790000002 * 1000).toISOString());
  });

  test('keeps the prompt verbatim and names its attachments', () => {
    expect(turns[0].content).toBe(
      'How do I prioritize CI?\nShort answer.\n\n*Image: board.png*\n\n*Attachment: notes.md (text/markdown, 2.0 KB)*',
    );
  });

  test('replaces every citation marker and lists the sources', () => {
    const reply = turns[1];
    expect(reply.content).not.toMatch(/[-]|【/);
    expect(
      reply.content.startsWith(
        '*Tools: searched the web ("garm pool priority"); ran code*\n\n' +
          'Pools are chosen by priority. [\\[1\\]](https://example.org/pools)[\\[2\\]](https://example.org/releases)',
      ),
    ).toBe(true);
    expect(reply.content).toContain(
      'Use labels for a fast lane [\\[2\\]](https://example.org/releases) and see [Runner docs](https://example.org/runners).',
    );
    expect(reply.content).toContain('Your notes agree \\[3\\], and Zellij works too.');
    expect(reply.content).toContain('```yaml\nruns-on: [linux, fast]\n```');
    expect(reply.content).not.toContain('memo');
    expect(
      reply.content.endsWith(
        [
          '**Sources**',
          '',
          '1. [Pools and scaling](https://example.org/pools)',
          '2. [Releases](https://example.org/releases)',
          '3. File: notes.md',
          '4. [Labels guide](https://example.org/labels)',
        ].join('\n'),
      ),
    ).toBe(true);
    expect(reply.citations).toEqual([
      { index: 1, url: 'https://example.org/pools', title: 'Pools and scaling' },
      { index: 2, url: 'https://example.org/releases', title: 'Releases' },
      { index: 3, title: 'notes.md', kind: 'file' },
      { index: 4, url: 'https://example.org/labels', title: 'Labels guide' },
    ]);
  });

  test('shows canvases and generated images', () => {
    expect(turns[3].content).toBe(
      '**Canvas: ci_plan**\n\n```python\nprint("fast lane")\n```\n\n*Generated image: a fast lane diagram*\n\nDone.',
    );
    expect(turns[3].citations).toBeUndefined();
  });

  test('tolerates malformed input', () => {
    expect(parseChatGptConversation(null).turns).toEqual([]);
    expect(parseChatGptConversation({ mapping: { a: { message: null } } }).turns).toEqual([]);
    // Without `current_node`, messages are ordered by time.
    const loose = parseChatGptConversation({
      mapping: {
        b: { message: message('b2', 'assistant', { content_type: 'text', parts: ['second'] }) },
        a: { message: message('a1', 'user', { content_type: 'text', parts: ['first'] }) },
      },
    });
    expect(loose.turns.map(t => t.content)).toEqual(['first', 'second']);
  });

  test('stripChatGptMarkers removes unexplained markers', () => {
    expect(stripChatGptMarkers(`a ${CITE('x')} b 【3†source】 ${ENTITY}`)).toBe('a  b  Zellij');
  });
});
