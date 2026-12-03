/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { taskPagePanel } from '../task-page-panel';

// The task page's `?panel=` names the popup it opens with (Intents.md, "Does":
// `cost`, `context` or `account`). The WebUI has no `version` popup, so a
// `version` link opens the page with no popup (Intents.md, the same section).
describe('the task page panel parameter', () => {
  it('opens the popup the parameter names', () => {
    expect(taskPagePanel({ panel: 'cost' })).toBe('cost');
    expect(taskPagePanel({ panel: 'context' })).toBe('context');
    expect(taskPagePanel({ panel: 'account' })).toBe('account');
  });

  it('opens no popup for version, an unknown name, a repeated or an absent parameter', () => {
    expect(taskPagePanel({ panel: 'version' })).toBeUndefined();
    expect(taskPagePanel({ panel: 'Cost' })).toBeUndefined();
    expect(taskPagePanel({ panel: '' })).toBeUndefined();
    expect(taskPagePanel({ panel: ['cost', 'context'] })).toBeUndefined();
    expect(taskPagePanel({})).toBeUndefined();
  });
});
