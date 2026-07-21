// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A plugin whose manifest carries fields an older host does not understand.
// It exists to prove the host relays unknown manifest fields verbatim.

export function activate(ctx) {
  ctx.registerPanel({ id: 'n' });
}
