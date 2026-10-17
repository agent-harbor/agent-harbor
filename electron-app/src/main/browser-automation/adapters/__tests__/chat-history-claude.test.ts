/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the Claude conversation normalizer.
 *
 * No mocks: the normalizer is pure. The fixture follows the shape of a live
 * `chat_conversations/{id}?tree=True&rendering_mode=messages` response
 * (branches, typed content blocks, citations with character ranges) with
 * invented content.
 */

import { test, expect } from '@playwright/test';
import { parseClaudeConversation } from '../../chat-history/claude.js';

// A character outside the BMP before the cited range: the API counts code
// points, JavaScript strings count UTF-16 units.
const CITED_TEXT = '🚀 Launch with `--model fable`. Then check `/status`.';
const CITED_START = [...'🚀 '].length;
const CITED_END = [...'🚀 Launch with `--model fable`.'].length;

const CONVERSATION = {
  uuid: 'conv-1',
  name: 'Switching models',
  model: 'claude-fable-5',
  current_leaf_message_uuid: 'm4',
  chat_messages: [
    {
      uuid: 'm1',
      parent_message_uuid: '00000000-0000-4000-8000-000000000000',
      index: 0,
      sender: 'human',
      created_at: '2026-07-02T19:13:40.000000Z',
      text: 'How do I switch models?\nIn the CLI.',
      content: [{ type: 'text', text: 'How do I switch models?\nIn the CLI.' }],
      attachments: [
        { file_name: '', file_type: 'txt', file_size: 2048, extracted_content: 'long pasted text' },
      ],
      files: [{ file_kind: 'image', file_name: 'screen.png', file_uuid: 'f1' }],
    },
    {
      uuid: 'm2',
      parent_message_uuid: 'm1',
      index: 1,
      sender: 'assistant',
      created_at: '2026-07-02T19:13:45.000000Z',
      content: [
        { type: 'thinking', thinking: 'private reasoning' },
        { type: 'tool_use', name: 'web_search', input: { query: 'cli model flag' } },
        {
          type: 'tool_result',
          name: 'web_search',
          content: [{ type: 'knowledge', title: 'R', url: 'https://example.org/r' }],
        },
        { type: 'tool_use', name: 'view', message: 'Reading the guide', input: { path: '/x' } },
        { type: 'text', text: 'Three ways:\n\n', citations: [] },
        {
          type: 'text',
          text: CITED_TEXT,
          citations: [
            {
              url: 'https://example.org/models',
              title: 'Model selection',
              start_index: CITED_START,
              end_index: CITED_END,
              sources: [{ url: 'https://example.org/models', title: 'Model selection' }],
            },
            {
              title: 'cli-guide.pdf',
              start_index: CITED_END + 1,
              end_index: [...CITED_TEXT].length,
            },
          ],
        },
        {
          type: 'tool_use',
          name: 'artifacts',
          input: {
            command: 'create',
            title: 'Switch script',
            type: 'application/vnd.ant.code',
            language: 'bash',
            content: 'claude --model fable',
          },
        },
      ],
    },
    // An abandoned branch: an earlier version of the reply.
    {
      uuid: 'm3',
      parent_message_uuid: 'm1',
      index: 1,
      sender: 'assistant',
      content: [{ type: 'text', text: 'Discarded reply' }],
    },
    {
      uuid: 'm4',
      parent_message_uuid: 'm2',
      index: 2,
      sender: 'human',
      created_at: '2026-07-02T19:14:00.000000Z',
      content: [],
      text: 'Thanks!',
      attachments: [],
      files: [],
    },
  ],
};

test.describe('parseClaudeConversation', () => {
  const { turns, model } = parseClaudeConversation(CONVERSATION);

  test('follows the current branch', () => {
    expect(model).toBe('claude-fable-5');
    expect(turns.map(t => [t.role, t.turnId])).toEqual([
      ['user', 'm1'],
      ['assistant', 'm2'],
      ['user', 'm4'],
    ]);
    expect(turns.map(t => t.content).join('\n')).not.toContain('Discarded reply');
    expect(turns[1].model).toBe('claude-fable-5');
    expect(turns[0].model).toBeUndefined();
    expect(turns[2].content).toBe('Thanks!');
  });

  test('keeps the prompt verbatim and names its attachments', () => {
    expect(turns[0].content).toBe(
      'How do I switch models?\nIn the CLI.\n\n*Attachment: pasted text (txt, 2.0 KB)*\n\n*Image: screen.png*',
    );
    expect(turns[0].timestamp).toBe('2026-07-02T19:13:40.000000Z');
  });

  test('renders citations at code-point offsets and summarizes tool calls', () => {
    const reply = turns[1];
    expect(reply.content).toBe(
      [
        '*Tool calls:*\n- searched the web: "cli model flag"\n- `view` — Reading the guide',
        'Three ways:',
        '🚀 Launch with `--model fable`.[\\[1\\]](https://example.org/models) Then check `/status`.\\[2\\]',
        '**Artifact: Switch script**\n\n```bash\nclaude --model fable\n```',
        '**Sources**\n\n1. [Model selection](https://example.org/models)\n2. File: cli-guide.pdf',
      ].join('\n\n'),
    );
    expect(reply.content).not.toContain('private reasoning');
    expect(reply.citations).toEqual([
      {
        index: 1,
        url: 'https://example.org/models',
        title: 'Model selection',
        citedText: 'Launch with `--model fable`.',
      },
      { index: 2, title: 'cli-guide.pdf', citedText: 'Then check `/status`.', kind: 'file' },
    ]);
  });

  test('concatenates text blocks the API split around a citation', () => {
    const split = parseClaudeConversation({
      chat_messages: [
        {
          uuid: 'a',
          index: 0,
          sender: 'assistant',
          content: [
            { type: 'text', text: 'Before ' },
            {
              type: 'text',
              text: 'cited',
              citations: [{ url: 'https://example.org/c', start_index: 0, end_index: 5 }],
            },
            { type: 'text', text: ' after.' },
          ],
        },
      ],
    });
    expect(split.turns[0].content).toBe(
      'Before cited[\\[1\\]](https://example.org/c) after.\n\n**Sources**\n\n1. [https://example.org/c](https://example.org/c)',
    );
  });

  test('tolerates malformed input', () => {
    expect(parseClaudeConversation(undefined).turns).toEqual([]);
    expect(
      parseClaudeConversation({ chat_messages: [null, 3, { sender: 'human' }] }).turns,
    ).toEqual([]);
  });
});
