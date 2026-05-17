/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  AGENT_HARBOR_SIDEBAR_FOCUS_COMMAND,
  AGENT_HARBOR_VIEW_CONTAINER_COMMAND,
  sidebarFocusCommandSequence,
} from '../sidebar-focus.js';
import { withTestLog } from './test-log.js';

describe('sidebar focus command routing', () => {
  it('unit_vscode_sidebar_focus_command_does_not_recurse_into_itself', () =>
    withTestLog('unit_vscode_sidebar_focus_command_does_not_recurse_into_itself', async log => {
      const sequence = sidebarFocusCommandSequence();
      await log.append(JSON.stringify({ sequence }));

      expect(sequence).toEqual([AGENT_HARBOR_VIEW_CONTAINER_COMMAND]);
      expect(sequence).not.toContain(AGENT_HARBOR_SIDEBAR_FOCUS_COMMAND);
    }));
});
