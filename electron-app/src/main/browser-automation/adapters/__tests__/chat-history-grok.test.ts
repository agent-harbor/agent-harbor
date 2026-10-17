/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the Grok conversation normalizer.
 *
 * No mocks: the normalizer is pure. The fixtures follow the shape of live
 * `response-node` and `load-responses` bodies (`<grok:render>` citation tags,
 * `cardAttachmentsJson`, `webSearchResults`) with invented content.
 */

import { test, expect } from '@playwright/test';
import { parseGrokConversation } from '../../chat-history/grok.js';

const tag = (cardId: string, citationId: number) =>
  `<grok:render card_id="${cardId}" card_type="citation_card" type="render_inline_citation">` +
  `<argument name="citation_id">${citationId}</argument></grok:render>`;

const RESPONSE_NODE = {
  responseNodes: [
    { responseId: 'u1', sender: 'human' },
    { responseId: 'a1', parentResponseId: 'u1', sender: 'assistant' },
    { responseId: 'a1-old', parentResponseId: 'u1', sender: 'assistant' },
    { responseId: 'u2', parentResponseId: 'a1', sender: 'human' },
    { responseId: 'a2', parentResponseId: 'u2', sender: 'assistant' },
  ],
};

const LOAD_RESPONSES = {
  responses: [
    {
      responseId: 'u1',
      sender: 'human',
      createTime: '2026-08-01T10:00:00.000Z',
      message: 'Is coffee fine before a long drive?\nAsking for a trip.',
      fileAttachmentsMetadata: [{ fileName: 'route.md', fileMimeType: 'text/markdown' }],
    },
    {
      responseId: 'a1-old',
      parentResponseId: 'u1',
      sender: 'assistant',
      createTime: '2026-08-01T10:00:05.000Z',
      message: 'Superseded answer',
    },
    {
      responseId: 'a1',
      parentResponseId: 'u1',
      sender: 'ASSISTANT',
      model: 'grok-4',
      createTime: '2026-08-01T10:00:10.000Z',
      message: `**In moderation, yes.**${tag('c1', 0)}\n\n- One cup is ~80 mg.${tag('c2', 1)}\n- Unknown card${tag('zz', 7)} is dropped.`,
      cardAttachmentsJson: [
        JSON.stringify({
          id: 'c1',
          type: 'render_inline_citation',
          cardType: 'citation_card',
          url: 'https://example.org/study',
        }),
        JSON.stringify({
          id: 'c2',
          cardType: 'citation_card',
          url: 'https://example.org/caffeine',
        }),
      ],
      webSearchResults: [
        { url: 'https://example.org/study', title: 'A driving study', preview: '…' },
        { url: 'https://example.org/caffeine', title: 'Caffeine content', preview: '…' },
        { url: 'https://example.org/extra', title: 'Uncited result', preview: '…' },
      ],
      xposts: [{ username: 'roadie', postId: '42', text: 'coffee!' }],
    },
    {
      responseId: 'u2',
      parentResponseId: 'a1',
      sender: 'human',
      createTime: '2026-08-01T10:01:00.000Z',
      message: 'Thanks',
    },
    {
      responseId: 'a2',
      parentResponseId: 'u2',
      sender: 'grok-4-auto',
      model: 'grok-4-auto',
      createTime: '2026-08-01T10:01:05.000Z',
      message: 'You are welcome.',
    },
  ],
};

test.describe('parseGrokConversation', () => {
  const { turns, model } = parseGrokConversation(LOAD_RESPONSES, RESPONSE_NODE);

  test('follows the newest branch', () => {
    expect(model).toBe('grok-4-auto');
    expect(turns.map(t => [t.role, t.turnId])).toEqual([
      ['user', 'u1'],
      ['assistant', 'a1'],
      ['user', 'u2'],
      ['assistant', 'a2'],
    ]);
    expect(turns[0].content).toBe(
      'Is coffee fine before a long drive?\nAsking for a trip.\n\n*Attachment: route.md (text/markdown)*',
    );
  });

  test('turns render tags into citation markers and lists all sources', () => {
    const reply = turns[1];
    expect(reply.model).toBe('grok-4');
    expect(reply.content).not.toContain('grok:render');
    expect(reply.content).toBe(
      [
        '**In moderation, yes.**[\\[1\\]](https://example.org/study)',
        '',
        '- One cup is ~80 mg.[\\[2\\]](https://example.org/caffeine)',
        '- Unknown card is dropped.',
        '',
        '**Sources**',
        '',
        '1. [A driving study](https://example.org/study)',
        '2. [Caffeine content](https://example.org/caffeine)',
        '3. [Uncited result](https://example.org/extra)',
        '4. [@roadie on X](https://x.com/roadie/status/42)',
      ].join('\n'),
    );
    expect(reply.citations?.map(c => c.index)).toEqual([1, 2, 3, 4]);
    expect(reply.citations?.[3]).toEqual({
      index: 4,
      url: 'https://x.com/roadie/status/42',
      title: '@roadie on X',
      kind: 'post',
    });
  });

  test('orders by time without a response tree, and tolerates junk', () => {
    const flat = parseGrokConversation({
      responses: [
        {
          responseId: 'b',
          sender: 'assistant',
          createTime: '2026-01-01T00:00:02Z',
          message: 'second',
        },
        { responseId: 'a', sender: 'human', createTime: '2026-01-01T00:00:01Z', message: 'first' },
        null,
      ],
    });
    expect(flat.turns.map(t => t.content)).toEqual(['first', 'second']);
    expect(parseGrokConversation(undefined).turns).toEqual([]);
  });
});
