/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Platform-Analytics PM3 — per-user prompt-feed ViewModel tests.
 *
 * `test_prompt_feed_store_single_user_prominence` (WebUI lowest layer): the feed
 * store selects ONLY the chosen user's authored messages, orders them with agent
 * output as secondary, and exposes the link targets (session timeline + Task
 * Details). `test_prompt_feed_no_automated_scoring`: the derived view exposes no
 * automated prompt-quality verdict/score. `test_prompt_feed_access_control`: the
 * per-org review policy authorizes only org/team admins and the reviewed user's
 * manager. Pure functions — no DOM/SolidJS.
 */

import { describe, it, expect } from 'vitest';
import type { PromptFeedPayload } from '@agent-harbor/rest-client';
import {
  buildPromptFeedView,
  canReviewPromptFeed,
  filterPromptFeed,
  sessionTimelineRoute,
  taskDetailsRoute,
} from '@agent-harbor/webui-shared/viewmodel/prompt-feed-view-vm';

// A representative feed for user `u-alice`. It also contains a message authored
// by a DIFFERENT user (`u-bob`) that leaked into the payload — the store must
// exclude it (single-user projection). Timestamps are deliberately out of order
// so the newest-first ordering is exercised.
const PAYLOAD: PromptFeedPayload = {
  userId: 'u-alice',
  items: [
    {
      id: 'm-2',
      authorUserId: 'u-alice',
      authorDisplayName: 'Alice',
      kind: 'follow_up',
      text: 'Please also add tests for the edge cases.',
      authoredAt: '2026-06-02T10:00:00Z',
      sessionId: 'sess-2',
      taskId: 'task-2',
      projectId: 'proj-web',
      agent: 'claude-code',
      model: 'claude-opus',
      context: [
        { kind: 'agent_response', summary: 'Agent: added 4 edge-case tests.' },
        { kind: 'activity', summary: 'tool: cargo test — 12 passed' },
      ],
    },
    {
      id: 'm-1',
      authorUserId: 'u-alice',
      authorDisplayName: 'Alice',
      kind: 'task_prompt',
      text: 'Implement the login page.',
      authoredAt: '2026-06-01T09:00:00Z',
      sessionId: 'sess-1',
      taskId: 'task-1',
      projectId: 'proj-web',
      agent: 'claude-code',
      model: 'claude-opus',
      context: [{ kind: 'agent_response', summary: 'Agent: created LoginPage.tsx.' }],
    },
    {
      id: 'm-3',
      authorUserId: 'u-alice',
      authorDisplayName: 'Alice',
      kind: 'feedback_response',
      text: 'Yes, use the dark theme.',
      authoredAt: '2026-06-03T11:00:00Z',
      sessionId: 'sess-3',
      taskId: 'task-3',
      projectId: 'proj-cli',
      agent: 'codex',
      model: 'gpt-4o',
      context: [],
    },
    // A message authored by another user — MUST be excluded by the store.
    {
      id: 'm-bob',
      authorUserId: 'u-bob',
      authorDisplayName: 'Bob',
      kind: 'task_prompt',
      text: "Bob's prompt that must not appear in Alice's feed.",
      authoredAt: '2026-06-04T12:00:00Z',
      sessionId: 'sess-bob',
      taskId: 'task-bob',
      projectId: 'proj-web',
      agent: 'claude-code',
      model: 'claude-opus',
      context: [],
    },
  ],
  reviewPolicy: {
    reviewedUserId: 'u-alice',
    allowedReviewerRoles: ['admin', 'owner'],
    allowedReviewerUserIds: ['u-manager'],
  },
};

describe('test_prompt_feed_store_single_user_prominence', () => {
  it('selects only the chosen user’s authored messages', () => {
    const view = buildPromptFeedView(PAYLOAD);
    // Bob's message is excluded — the feed is a single-user projection.
    expect(view.items.every(i => i.authorUserId === 'u-alice')).toBe(true);
    expect(view.items.map(i => i.id)).not.toContain('m-bob');
    expect(view.items).toHaveLength(3);
  });

  it('orders authored messages newest-first with agent output kept as secondary context', () => {
    const view = buildPromptFeedView(PAYLOAD);
    // Newest-first: m-3 (Jun 3) → m-2 (Jun 2) → m-1 (Jun 1).
    expect(view.items.map(i => i.id)).toEqual(['m-3', 'm-2', 'm-1']);

    // The authored text is the PRIMARY material, carried in full.
    const followUp = view.items.find(i => i.id === 'm-2')!;
    expect(followUp.text).toBe('Please also add tests for the edge cases.');

    // Agent output is retained ONLY as secondary, de-emphasized context beneath
    // the authored message — never promoted to a top-level authored item.
    expect(followUp.context).toEqual([
      { kind: 'agent_response', summary: 'Agent: added 4 edge-case tests.' },
      { kind: 'activity', summary: 'tool: cargo test — 12 passed' },
    ]);
    // None of the context entries are themselves authored items in the feed.
    const contextSummaries = view.items.flatMap(i => i.context.map(c => c.summary));
    expect(view.items.map(i => i.text)).not.toEqual(expect.arrayContaining(contextSummaries));
  });

  it('exposes the session-timeline and Task Details link targets for each item', () => {
    const view = buildPromptFeedView(PAYLOAD);
    const first = view.items[0]!; // m-3
    expect(first.links.sessionTimelineRoute).toBe('/analytics/sessions/sess-3');
    expect(first.links.taskDetailsRoute).toBe('/tasks/task-3');
    // Every item exposes both link targets.
    expect(view.items.every(i => i.links.sessionTimelineRoute && i.links.taskDetailsRoute)).toBe(
      true,
    );
    // The link builders encode ids.
    expect(sessionTimelineRoute('a/b')).toBe('/analytics/sessions/a%2Fb');
    expect(taskDetailsRoute('a/b')).toBe('/tasks/a%2Fb');
  });

  it('derives filter facets and filters by project, agent/model and time range', () => {
    const view = buildPromptFeedView(PAYLOAD);
    // Facets are derived from the in-scope items only.
    expect(view.facets.projects.map(p => p.value)).toEqual(['proj-cli', 'proj-web']);
    expect(view.facets.agents.map(a => a.value)).toEqual(['claude-code', 'codex']);
    // By the name shown ("GPT-4o", "Opus"), the id the value.
    expect(view.facets.models.map(m => m.value)).toEqual(['gpt-4o', 'claude-opus']);
    expect(view.facets.models.map(m => m.label)).toEqual(['GPT-4o', 'Opus']);

    // Filter by project.
    expect(filterPromptFeed(view, { projectId: 'proj-cli' }).map(i => i.id)).toEqual(['m-3']);
    // Filter by agent/model.
    expect(filterPromptFeed(view, { model: 'claude-opus' }).map(i => i.id)).toEqual(['m-2', 'm-1']);
    // Filter by time range (inclusive bounds).
    expect(
      filterPromptFeed(view, { fromTs: '2026-06-02T00:00:00Z', toTs: '2026-06-02T23:59:59Z' }).map(
        i => i.id,
      ),
    ).toEqual(['m-2']);
    // No filter returns everything (newest-first preserved).
    expect(filterPromptFeed(view, {}).map(i => i.id)).toEqual(['m-3', 'm-2', 'm-1']);
  });

  it('handles an empty feed without throwing', () => {
    const view = buildPromptFeedView({
      userId: 'u-x',
      items: [],
      reviewPolicy: {
        reviewedUserId: 'u-x',
        allowedReviewerRoles: [],
        allowedReviewerUserIds: [],
      },
    });
    expect(view.items).toEqual([]);
    expect(view.facets).toEqual({ projects: [], agents: [], models: [] });
  });
});

describe('test_prompt_feed_no_automated_scoring', () => {
  it('exposes no automated prompt-quality verdict/score on any derived item', () => {
    const view = buildPromptFeedView(PAYLOAD);
    for (const item of view.items) {
      // The feed is raw material for human judgment: no scoring surface exists.
      const keys = Object.keys(item);
      for (const forbidden of ['score', 'rating', 'verdict', 'quality', 'grade', 'sentiment']) {
        expect(keys).not.toContain(forbidden);
      }
      // Defensive: no nested field carries a numeric score either.
      const bag = item as unknown as Record<string, unknown>;
      expect(bag['score']).toBeUndefined();
      expect(bag['qualityScore']).toBeUndefined();
    }
  });
});

describe('test_prompt_feed_access_control', () => {
  const policy = PAYLOAD.reviewPolicy;

  it('authorizes an org/team admin by role', () => {
    expect(canReviewPromptFeed({ userId: 'u-admin', roles: ['admin'] }, policy)).toBe(true);
    expect(canReviewPromptFeed({ userId: 'u-owner', roles: ['owner'] }, policy)).toBe(true);
  });

  it('authorizes the reviewed user’s manager by the per-org review policy', () => {
    // The manager holds no admin role but is explicitly listed in the policy.
    expect(canReviewPromptFeed({ userId: 'u-manager', roles: ['viewer'] }, policy)).toBe(true);
  });

  it('denies an unauthorized viewer (neither admin nor the listed manager)', () => {
    expect(canReviewPromptFeed({ userId: 'u-random', roles: ['viewer'] }, policy)).toBe(false);
    // A user reviewing their OWN feed is not implicitly authorized.
    expect(canReviewPromptFeed({ userId: 'u-alice', roles: ['operator'] }, policy)).toBe(false);
  });
});
