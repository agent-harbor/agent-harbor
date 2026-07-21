// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A minimal LIVE-events consumer (F3). It composes ONLY through the host broker:
// at activation it discovers the forge providers for a repo and opens a live
// `subscribe(repo, sink)` on each. Every ForgeEvent the provider emits (driven by a
// verified inbound webhook the server forwarded) fires the sink IN THIS worker,
// where the consumer contributes an inbox card + a panel frame — the consumer never
// sees a token, a network call, or the provider's peer. This is the push analog of
// the X5 repo-stats aggregator's pull composition.

// The repos this consumer watches — one per forge. `listProviders` for a repo
// whose forge has no running provider simply returns [], so watching several
// forges is inert until that forge's provider is enabled (F3 Round 2 adds the
// gitlab repo; a github-only deployment is unaffected).
const REPOS = [
  { provider: 'github', owner: 'acme', name: 'core' },
  { provider: 'gitlab', owner: 'acme', name: 'core' },
];
const PANEL = 'forge-watch:forge-events';
const INBOX = 'forge-watch:forge-event';

function summarize(ev) {
  switch (ev.kind) {
    case 'pr.opened':
      return `PR #${ev.pr.number} opened: ${ev.pr.title}`;
    case 'pr.merged':
      return `PR #${ev.prNumber} merged`;
    case 'pr.closed':
      return `PR #${ev.prNumber} closed`;
    case 'pr.review_requested':
      return `PR #${ev.prNumber} review requested from ${ev.reviewer.login}`;
    case 'pr.review_submitted':
      return `PR #${ev.review.prNumber} review ${ev.review.decision} by ${ev.review.reviewer.login}`;
    default:
      return `event ${ev.kind}`;
  }
}

export async function activate(ctx) {
  const seen = [];
  let seq = 0;

  for (const repo of REPOS) {
    const providers = await ctx.listProviders('forge.provider', repo);
    for (const p of providers) {
      await ctx.subscribeService('forge.provider', p.plugin, repo, ev => {
        const line = summarize(ev);
        seen.push(line);
        // Contribute an actionable inbox card for the live event…
        ctx.upsertInbox(INBOX, {
          id: `evt-${seq++}`,
          kind: ev.kind,
          title: line,
          urgency: 'normal',
          state: 'pending',
          actions: [],
          ts: seq,
        });
        // …and re-render the panel with the running event log.
        ctx.pushWebFrame(PANEL, `<ul>${seen.map(s => `<li>${s}</li>`).join('')}</ul>`, 'outer');
      });
    }
  }

  // Initial (empty) panel so the surface exists before any event arrives.
  ctx.pushWebFrame(PANEL, '<ul></ul>', 'outer');
}
