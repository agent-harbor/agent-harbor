/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The popup a task page opens with, named by its `?panel=` query
 * (`/tasks/<id>?panel=cost|context|account`). The app opens it for a link or
 * a popup intent with no live viewer (specs/Intents.md, "Does";
 * specs/Handling-AH-URL-Scheme.md § No viewer).
 */
export type TaskPagePanel = 'cost' | 'context' | 'account';

const PANELS: readonly string[] = ['cost', 'context', 'account'];

/**
 * The popup the query names, or `undefined` when it names none the WebUI has.
 * `version` has no WebUI popup, so a `version` link opens the page with no
 * popup (Intents.md, the same section). An unknown or empty name, and a
 * repeated parameter (which the router reads as a list), open none.
 */
export function taskPagePanel(query: { panel?: unknown }): TaskPagePanel | undefined {
  const value = query.panel;
  return typeof value === 'string' && PANELS.includes(value) ? (value as TaskPagePanel) : undefined;
}
