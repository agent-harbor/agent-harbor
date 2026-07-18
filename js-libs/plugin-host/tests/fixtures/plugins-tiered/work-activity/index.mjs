// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A COMMERCIAL-tier plugin: it targets the activity-feed extension point, so it
// must never load on an OSS deployment. When loaded (commercial only), it
// contributes informational per-user activity items — the host owns their
// ordering + sanitization and NEVER fetches them on OSS.
export function activate(ctx) {
  ctx.registerPanel({ id: 'wa' });

  // Two informational items in reverse sort order, to prove the host — not the
  // plugin — owns ordering (the sortKey=1 item must lead regardless).
  ctx.pushActivity('work-activity:user-activity', {
    id: 'act-2',
    kind: 'issue.created',
    sortKey: 2,
    ts: 20,
    title: 'Opened issue #17 in acme/core',
    body: 'Flaky test on the webui pipeline',
    links: [{ label: 'View issue', href: 'https://example.com/acme/core/issues/17' }],
  });
  ctx.pushActivity('work-activity:user-activity', {
    id: 'act-1',
    kind: 'review.performed',
    sortKey: 1,
    ts: 10,
    title: 'Performed a code review on PR #101',
    body: 'Approved after one round of comments',
    links: [{ label: 'View review', href: 'https://example.com/acme/core/pull/101' }],
  });
}
