// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// An OSS-tier plugin: panel + inbox-item + slot (all OSS). Loads everywhere.
export function activate(ctx) {
  ctx.registerPanel({ id: 'repo-overview' });
}
