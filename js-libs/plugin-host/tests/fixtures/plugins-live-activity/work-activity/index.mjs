// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A COMMERCIAL-tier plugin (Plugin-Framework X9a). It targets the `activity-feed`
// extension point, which is commercial-only — so on an OSS deployment the host
// drops it BEFORE spawning any worker (`deploymentAdmitsPlugin`), and it never
// runs, fetches, or emits. It is a STANDALONE contributor: it consumes no service
// and provides none; it only pushes informational per-user activity items. The
// host owns their ordering + sanitization and NEVER fetches them on OSS.
//
// This fixture exists to exercise the commercial `activity/item` auto-feed leg
// end-to-end: a supervised `serve.ts` host loads it (commercial only), streams its
// items up as `activity/item` protocol lines, and the server relays them onto
// GET /api/v1/plugin/activity — the leg X8a/X8b/X8c could not exercise because no
// commercial fixture existed.
export async function activate(ctx) {
  ctx.registerPanel({ id: 'user-activity' });

  // Two informational items pushed in REVERSE sort order, to prove the host — not
  // the plugin — owns ordering (the sortKey=1 item must lead regardless).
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
