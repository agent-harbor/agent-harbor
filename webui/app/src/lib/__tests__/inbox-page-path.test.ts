/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The page an inbox item opens, and the item a page shows
 * (specs/Inbox-Prioritization.md § Inbox Items, `unreviewed_note`: "Opening
 * it opens the Notes page focused on that note … on the hub that holds it").
 * Pure functions over items in the shape `GET /api/v1/inbox` serves; nothing
 * is stood in for.
 */

import { describe, expect, it } from 'vitest';

import type { InboxItem } from '@agent-harbor/rest-client';

import { inboxItemHref, inboxNoteKeyOfPage } from '../inbox-page-path';

const NOTE = '0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f';

const base: InboxItem = {
  id: 's-1@1',
  kind: 'ended_turn',
  session: { id: 's-1', agent: 'claude', status: 'running' },
  priority: 'normal',
  effectivePriority: 'normal',
  position: 1,
  explanation: 'Normal priority · waiting 2 minutes',
  enteredAt: '2026-12-07T10:00:00Z',
};

const note: InboxItem = {
  id: `note:${NOTE}`,
  kind: 'unreviewed_note',
  priority: 'low',
  effectivePriority: 'low',
  position: 2,
  explanation: 'Note · rotate the key · waiting 2 hours',
  enteredAt: '2026-12-07T08:00:00Z',
  note: {
    id: NOTE,
    capturedAt: '2026-12-07T08:00:00Z',
    surface: 'phone-app',
    excerpt: 'rotate the key',
  },
};

describe('inboxItemHref', () => {
  it("opens a session's item on its task page, in the page's scope", () => {
    expect(inboxItemHref(base, { org_id: 'o' })).toBe('/tasks/s-1?org_id=o');
  });

  it("opens this hub's note on the Notes page focused on it", () => {
    expect(inboxItemHref(note, { org_id: 'o' })).toBe(`/notes?note=${NOTE}`);
  });

  it("opens a connected server's note on the inbox page, which this page can show", () => {
    expect(inboxItemHref({ ...note, server: 'gpu-1' })).toBe(
      `/inbox?item=${encodeURIComponent(`note:${NOTE}`)}`,
    );
  });
});

describe('inboxNoteKeyOfPage', () => {
  it('names the note the Notes page focuses', () => {
    expect(inboxNoteKeyOfPage('/notes', `?note=${NOTE}`)).toBe(`note:${NOTE}`);
    expect(inboxNoteKeyOfPage('/notes/', `?status=all&note=${NOTE}`)).toBe(`note:${NOTE}`);
  });

  it('names nothing on another page, or on the Notes page with no note focused', () => {
    expect(inboxNoteKeyOfPage('/notes', '?status=all')).toBeNull();
    expect(inboxNoteKeyOfPage('/tasks/s-1', `?note=${NOTE}`)).toBeNull();
    expect(inboxNoteKeyOfPage('/inbox', '?item=s-1')).toBeNull();
  });
});
