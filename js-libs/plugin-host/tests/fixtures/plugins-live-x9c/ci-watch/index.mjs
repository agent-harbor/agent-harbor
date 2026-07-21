// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A minimal LIVE-CI-events consumer (F3 Round 2), the CI analog of `forge-watch`.
// It composes ONLY through the host broker: at activation it discovers the
// `ci.provider@1` providers for a repo and opens a live `subscribe(repo, sink)` on
// each. Every CiEvent the provider emits (driven by a verified inbound GitHub
// Actions webhook the server forwarded) fires the sink IN THIS worker, where the
// consumer contributes an inbox card + a panel frame — the consumer never sees a
// token, a network call, or the provider's peer. This is the push analog of the X5
// repo-stats aggregator's pull composition, over the frozen `CiEvent` shape.

const REPO = { provider: 'github', owner: 'acme', name: 'core' };
const PANEL = 'ci-watch:ci-events';
const INBOX = 'ci-watch:ci-event';

function summarize(ev) {
  switch (ev.kind) {
    case 'run.started':
      return `run ${ev.run.id} started (${ev.run.project ?? ev.run.ref}): ${ev.run.conclusion}`;
    case 'run.completed':
      return `run ${ev.run.id} ${ev.run.conclusion} (${ev.run.project ?? ev.run.ref})`;
    case 'job.completed':
      return `job ${ev.job.name} ${ev.job.conclusion} (run ${ev.job.runId})`;
    default:
      return `event ${ev.kind}`;
  }
}

export async function activate(ctx) {
  const seen = [];
  let seq = 0;

  const providers = await ctx.listProviders('ci.provider', REPO);
  for (const p of providers) {
    await ctx.subscribeService('ci.provider', p.plugin, REPO, ev => {
      const line = summarize(ev);
      seen.push(line);
      // Contribute an actionable inbox card for the live CI event…
      ctx.upsertInbox(INBOX, {
        id: `ci-${seq++}`,
        kind: ev.kind,
        title: line,
        urgency: ev.kind === 'run.completed' && ev.run.conclusion === 'failure' ? 'high' : 'normal',
        state: 'pending',
        actions: [],
        ts: seq,
      });
      // …and re-render the panel with the running event log.
      ctx.pushWebFrame(PANEL, `<ul>${seen.map(s => `<li>${s}</li>`).join('')}</ul>`, 'outer');
    });
  }

  // Initial (empty) panel so the surface exists before any event arrives.
  ctx.pushWebFrame(PANEL, '<ul></ul>', 'outer');
}
