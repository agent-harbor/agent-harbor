// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The `repo-stats` aggregator (X5) — PLATFORM-AGNOSTIC. It composes whatever
// `forge.provider` + `ci.provider` implementations the host registry hands back,
// addressing each by the runtime provider id (never a hard-coded platform name),
// over real host-brokered service/invoke round-trips. This source contains ZERO
// forge-/CI-vendor-specific code, which the X5 tests assert byte-for-byte: adding
// a new provider is a new package and NO change here.

const FORGE = 'forge.provider';
const CI = 'ci.provider';

export async function activate(ctx) {
  let mergedCommits = 0;
  let mergedPrs = 0;
  const reviewers = {};
  const repos = [];
  const overdue = [];
  const providerThreads = {};

  // Enumerate the forge providers the registry resolved us to, then compose them.
  const forges = await ctx.listProviders(FORGE);
  for (const p of forges) {
    const reposRes = await ctx.invokeService(FORGE, p.plugin, 'listRepositories', {});
    providerThreads[p.plugin] = reposRes.threadId;
    for (const repo of reposRes.items ?? []) {
      repos.push(`${repo.owner}/${repo.name}`);

      const commits = await ctx.invokeService(FORGE, p.plugin, 'listCommits', { repo });
      for (const c of commits.items ?? []) if (c.mergedAt) mergedCommits += 1;

      const prs = await ctx.invokeService(FORGE, p.plugin, 'listPullRequests', { repo });
      for (const pr of prs.items ?? []) {
        if (pr.state === 'merged') mergedPrs += 1;
        if (pr.reviewRequestedAt && !pr.firstReviewAt) {
          overdue.push({ provider: p.plugin, number: pr.number });
        }
      }

      const reviews = await ctx.invokeService(FORGE, p.plugin, 'listReviews', { repo });
      for (const rv of reviews.items ?? []) {
        if (rv.reviewer && rv.reviewer.kind === 'human') {
          reviewers[rv.reviewer.login] = (reviewers[rv.reviewer.login] ?? 0) + 1;
        }
      }
    }
  }

  // Compose the CI providers: current status per project + custom-metric count.
  const ciStatus = {};
  const avgJob = {};
  let ciMetricCount = 0;
  const ciProviders = await ctx.listProviders(CI);
  for (const p of ciProviders) {
    const runsRes = await ctx.invokeService(CI, p.plugin, 'listRuns', {});
    for (const run of runsRes.items ?? []) {
      const project = run.project ?? 'default';
      const cur = ciStatus[project];
      if (!cur || run.startedAt >= cur.startedAt) {
        ciStatus[project] = { conclusion: run.conclusion, startedAt: run.startedAt, id: run.id };
      }
    }
    const jobsRes = await ctx.invokeService(CI, p.plugin, 'listJobs', {});
    for (const j of jobsRes.items ?? []) {
      if (typeof j.durationMs === 'number') {
        const project = j.project ?? 'default';
        const acc = avgJob[project] ?? { sum: 0, count: 0 };
        acc.sum += j.durationMs;
        acc.count += 1;
        avgJob[project] = acc;
      }
    }
    const metricsRes = await ctx.invokeService(CI, p.plugin, 'fetchMetrics', {});
    ciMetricCount += (metricsRes.items ?? []).length;
  }

  const providerList = forges.map(f => f.plugin).sort();
  const threadLine = Object.keys(providerThreads)
    .sort()
    .map(k => `${k}:${providerThreads[k]}`)
    .join(',');
  const reviewerList = Object.keys(reviewers)
    .sort()
    .map(login => `<li>${login}: ${reviewers[login]}</li>`)
    .join('');

  // Render the panel from the composed (cached) provider data. Re-rendering on a
  // `refresh` contribution/event bumps a counter WITHOUT re-composing providers,
  // so the LiveView round-trip is proven end-to-end (host → worker onEvent →
  // new frame → host) without re-authenticating any provider.
  const sortedRepos = repos.slice().sort();
  let refreshCount = 0;
  const renderWeb = () =>
    ctx.pushWebFrame(
      'repo-stats:repo-overview',
      `<section data-ah-panel="repo-overview">` +
        `<h3>Repository Stats</h3>` +
        `<p class="providers">providers: ${providerList.join(', ')}</p>` +
        `<p class="repos">repos: ${sortedRepos.join(', ')}</p>` +
        `<ul class="counts"><li>merged commits: ${mergedCommits}</li><li>merged PRs: ${mergedPrs}</li></ul>` +
        `<ul class="reviewers">${reviewerList}</ul>` +
        `<p class="metrics">ci metrics: ${ciMetricCount}</p>` +
        `<p class="threads" data-threads="${threadLine}"></p>` +
        `<p class="refresh-count">refreshed: ${refreshCount}</p>` +
        `<button data-ah-action="refresh" type="button">Refresh</button>` +
        `</section>`,
      'outer',
    );
  // The X8b TUI panel frame: an ANSI terminal render of the SAME composed data.
  // The bold title (SGR 1) proves the cells came through the VT compositor; CRLFs
  // reset each row to column 0. `refreshed:` bumps on a `refresh` round-trip.
  const renderTui = () =>
    ctx.pushTuiFrame(
      'repo-stats:repo-overview',
      `\u001b[1mRepository Stats\u001b[0m\r\n` +
        `providers: ${providerList.join(', ')}\r\n` +
        `merged commits: ${mergedCommits}  merged PRs: ${mergedPrs}\r\n` +
        `refreshed: ${refreshCount}`,
    );
  // The X8b host-managed status-bar slot: a tiny task-badge-style summary.
  const renderSlot = () =>
    ctx.pushSlotFrame('repo-stats:badge', {
      location: 'status-bar',
      tui: `repo-stats: ${mergedPrs} PRs`,
      box: { w: 24, h: 1 },
    });
  const render = () => {
    renderWeb();
    renderTui();
    renderSlot();
  };
  render();

  ctx.onEvent(event => {
    // A web `Refresh` button click OR a TUI `r`/`Enter` key (the X8b key
    // round-trip) bumps the counter WITHOUT re-composing providers and pushes a
    // fresh frame — proving host → worker onEvent → new frame → host end-to-end.
    const isRefreshAction = event.type === 'action' && event.name === 'refresh';
    const isRefreshKey =
      event.type === 'key' && (event.name === 'r' || event.name === 'R' || event.name === 'Enter');
    if (isRefreshAction || isRefreshKey) {
      refreshCount += 1;
      render();
    }
  });

  for (const o of overdue) {
    ctx.upsertInbox('repo-stats:review-waiting', {
      id: `review-${o.provider}-${o.number}`,
      kind: 'pr.review-requested',
      title: `PR #${o.number} waiting for review`,
      urgency: 'high',
      state: 'pending',
      actions: [
        { id: 'open', label: 'Open', kind: 'open' },
        { id: 'snooze', label: 'Snooze', kind: 'snooze' },
      ],
      ts: 0,
    });
  }
  for (const project of Object.keys(ciStatus)) {
    if (ciStatus[project].conclusion === 'failure') {
      ctx.upsertInbox('repo-stats:ci-broken', {
        id: `ci-broken-${project}`,
        kind: 'ci.broken',
        title: `CI broken on ${project}`,
        urgency: 'critical',
        state: 'pending',
        actions: [
          { id: 'open', label: 'Open run', kind: 'open' },
          { id: 'dismiss', label: 'Dismiss', kind: 'dismiss' },
        ],
        ts: 0,
      });
    }
  }
}
