// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A COMMERCIAL-tier plugin: it targets the activity-feed extension point, so it
// must never load on an OSS deployment.
export function activate(ctx) {
  ctx.registerPanel({ id: 'wa' });
}
