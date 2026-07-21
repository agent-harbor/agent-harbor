// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Plugin-Framework X7b — the JS host models that drive the live WebUI dashboard
 * inbox cards + commercial activity-feed cards. Mirrors the Rust
 * `ah_plugin_protocol::inbox` / `::activity` behavior: host-owned attribution +
 * ordering, the closed action vocabulary + terminal semantics, the commercial
 * tier gate (never-fetched on OSS), and host sanitization.
 */

import { describe, it, expect } from 'vitest';
import { InboxModel } from '../src/inbox.js';
import { buildActivityFeed } from '../src/activity.js';

describe('InboxModel (X7b host-owned inbox)', () => {
  it('attributes plugin items and orders agent-before-plugin within a band', () => {
    const m = new InboxModel();
    m.upsert('repo-stats:review-waiting', {
      id: 'review-102',
      kind: 'pr.review-requested',
      title: 'PR #102 waiting for review',
      urgency: 'high',
      ts: 5,
      actions: [{ id: 'snooze', label: 'Snooze', kind: 'snooze' }],
    });
    m.upsertAgentTask({
      id: 'sess-42',
      kind: 'agent.needs-input',
      title: 'Session needs input',
      urgency: 'high',
      ts: 9,
    });
    m.upsert('repo-stats:ci-broken', {
      id: 'ci-core',
      kind: 'ci.broken',
      title: 'CI broken on core',
      urgency: 'critical',
      ts: 1,
      actions: [{ id: 'dismiss', label: 'Dismiss', kind: 'dismiss' }],
    });

    const cards = m.rendered();
    // Critical leads; then within the `high` band agent-before-plugin.
    expect(cards.map(c => c.kind)).toEqual([
      'ci.broken',
      'agent.needs-input',
      'pr.review-requested',
    ]);
    expect(cards[1]!.isPlugin).toBe(false);
    expect(cards[1]!.source).toBe('agent');
    expect(cards[2]!.isPlugin).toBe(true);
    expect(cards[2]!.source).toBe('repo-stats');
  });

  it('resolves a dismiss action to a contribution/event and drops the item', () => {
    const m = new InboxModel();
    m.upsert('repo-stats:ci-broken', {
      id: 'ci-core',
      kind: 'ci.broken',
      title: 'CI broken on core',
      urgency: 'critical',
      ts: 1,
      actions: [{ id: 'dismiss', label: 'Dismiss', kind: 'dismiss' }],
    });
    const outcome = m.onAction('repo-stats:ci-broken', 'ci-core', 'dismiss', 'web');
    expect(outcome?.kind).toBe('dismiss');
    expect(outcome?.event.type).toBe('action');
    expect(outcome?.event.value.itemId).toBe('ci-core');
    // Terminal → drops out of the rendered snapshot immediately.
    expect(m.rendered()).toHaveLength(0);
  });

  it('rejects unknown action kinds (closed vocabulary)', () => {
    const m = new InboxModel();
    m.upsert('p:c', {
      id: 'x',
      kind: 'k',
      title: 't',
      urgency: 'normal',
      actions: [{ id: 'weird', label: 'Weird', kind: 'explode' }],
    });
    expect(m.onAction('p:c', 'x', 'weird', 'web')).toBeUndefined();
    // The invalid action is also filtered out of the rendered card.
    expect(m.rendered()[0]!.actions).toHaveLength(0);
  });
});

describe('buildActivityFeed (X7b commercial activity feed)', () => {
  const produce = () => [
    {
      contributionId: 'work-activity:user-activity',
      item: { id: 'act-2', kind: 'issue.created', sortKey: 2, ts: 20, title: 'second' },
    },
    {
      contributionId: 'work-activity:user-activity',
      item: {
        id: 'act-1',
        kind: 'review.performed',
        sortKey: 1,
        ts: 10,
        title: '\x1b[31m<b>first</b>\x07',
      },
    },
  ];

  it('never invokes the producer on OSS (never fetched)', () => {
    let fetched = false;
    const feed = buildActivityFeed('oss', () => {
      fetched = true;
      return produce();
    });
    expect(feed).toBeUndefined();
    expect(fetched).toBe(false);
  });

  it('orders by sortKey and sanitizes on commercial', () => {
    const feed = buildActivityFeed('commercial', produce)!;
    expect(feed).toHaveLength(2);
    // Host order by sortKey regardless of input order.
    expect(feed[0]!.kind).toBe('review.performed');
    // Sanitized: no ANSI/control/markup survives.
    expect(feed[0]!.title).not.toContain('\x1b');
    expect(feed[0]!.title).not.toContain('<');
  });
});
