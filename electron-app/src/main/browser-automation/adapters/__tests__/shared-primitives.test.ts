/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the shared base-adapter primitives that both the chat-history
 * listing path (`listChats`) and the `ah threads` path (`listThreads` /
 * `extractConversationMarkdown`) funnel through:
 *
 *  - `finalizeThreadSummaries` — dedup by id + limit, shared by every
 *    `listChats`/`listThreads`.
 *  - `formatConversationTurns` — role-heading Markdown, shared by the base and
 *    Gemini conversation extractors.
 *
 * These are `protected` on `ChatServiceAdapter`; we drive them through the
 * concrete `ChatGptAdapter` via a typed accessor so the tests exercise the real
 * shared code (no reimplementation).
 */

import { test, expect } from '@playwright/test';
import { ChatGptAdapter } from '../chatgpt/index.js';
import type { ChatSummary, RawThreadSummary, ConversationTurn } from '../types.js';

interface SharedPrimitives {
  finalizeThreadSummaries(raw: RawThreadSummary[], options?: { limit?: number }): ChatSummary[];
  formatConversationTurns(turns: ConversationTurn[]): string;
}

function primitives(): SharedPrimitives {
  return new ChatGptAdapter() as unknown as SharedPrimitives;
}

test.describe('finalizeThreadSummaries (shared list primitive)', () => {
  test('dedups by id keeping the first occurrence', () => {
    const out = primitives().finalizeThreadSummaries([
      { id: 'a', title: 'First A', url: '/c/a' },
      { id: 'b', title: 'B', url: '/c/b' },
      { id: 'a', title: 'Second A', url: '/c/a2' },
    ]);
    expect(out.map(c => c.id)).toEqual(['a', 'b']);
    expect(out[0].title).toBe('First A');
  });

  test('drops rows without an id', () => {
    const out = primitives().finalizeThreadSummaries([
      { id: '', title: 'no id' },
      { id: 'keep', title: 'keep' },
    ]);
    expect(out.map(c => c.id)).toEqual(['keep']);
  });

  test('applies the limit option after dedup', () => {
    const raw: RawThreadSummary[] = Array.from({ length: 5 }, (_, i) => ({ id: `c${i}` }));
    expect(primitives().finalizeThreadSummaries(raw, { limit: 2 })).toHaveLength(2);
    expect(primitives().finalizeThreadSummaries(raw)).toHaveLength(5);
  });
});

test.describe('formatConversationTurns (shared extraction primitive)', () => {
  test('renders role headings joined by blank lines and trims content', () => {
    const md = primitives().formatConversationTurns([
      { role: 'user', content: '  Hello  ' },
      { role: 'assistant', content: 'Hi there' },
      { role: 'system', content: 'ctx' },
    ]);
    expect(md).toBe('## User\n\nHello\n\n## Assistant\n\nHi there\n\n## System\n\nctx');
  });

  test('drops empty/whitespace-only turns', () => {
    const md = primitives().formatConversationTurns([
      { role: 'user', content: 'Q' },
      { role: 'assistant', content: '   ' },
    ]);
    expect(md).toBe('## User\n\nQ');
  });
});
