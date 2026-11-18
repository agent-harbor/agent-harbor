// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * options-probe — a fixture plugin for `tests/plugin-options.test.ts`. It
 * declares a `duration`, an `int`, a `json` and a required `string` option and
 * pushes, as its web frame, what it sees: the options at activation and the
 * object each `onOptionsChanged` call receives, with the worker's thread id and a
 * counter that only survives if the worker is not restarted.
 */

export async function activate(ctx) {
  const id = ctx.registerPanel({ id: 'probe', title: 'Options probe' });
  let changes = 0;
  const push = (reason, options) =>
    ctx.pushWebFrame(
      id,
      JSON.stringify({
        reason,
        options,
        changes,
        thread: ctx.threadId,
        tenant: ctx.tenant ?? null,
        scope: ctx.scope,
        frozen: Object.isFrozen(ctx.options),
        // The handler runs after `ctx.options` was replaced.
        current: options === ctx.options,
      }),
    );
  push('activate', ctx.options);
  ctx.onOptionsChanged(next => {
    changes += 1;
    push('changed', next);
  });
}
