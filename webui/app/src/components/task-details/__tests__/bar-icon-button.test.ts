/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

import {
  barIconButtonClass,
  barIconToneClass,
} from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';

const WEBUI = join(__dirname, '../../../../..');

describe('the bar icon buttons share one look (the operator, 2026-11-19)', () => {
  it('one colour at rest, one when on, and one focus ring', () => {
    const rest = barIconButtonClass();
    expect(rest).toContain('text-secondary');
    expect(rest.split(/\s+/)).not.toContain('text-muted');
    expect(rest).toContain('focus-visible:ring-brand/60');
    // Pressed (an open menu, a toggled panel) is a fill (a brand tint) with
    // the heading text, never only a ring nor brand-coloured text, so it
    // never reads as the focus ring (modals-and-popups.md POP-13, WUI-HF-8).
    const on = barIconButtonClass({ on: true }).split(/\s+/);
    expect(on).toContain('bg-brand/15');
    expect(on).toContain('text-heading');
    expect(on).not.toContain('text-brand');
    expect(on).not.toContain('text-secondary');
    expect(barIconToneClass()).toContain('text-secondary');
  });

  it('every icon action of the top bar and the status bar uses it', () => {
    for (const file of [
      'shared/src/components/task-details/PageTopBar.tsx',
      'shared/src/components/task-details/ShareControl.tsx',
      'shared/src/components/task-details/TaskDetailsShell.tsx',
      'shared/src/components/common/InputRequiredIndicator.tsx',
      'app/src/components/task-details/OpenInIdeButton.tsx',
      'app/src/components/common/InboxNavigation.tsx',
      'app/src/components/layout/HamburgerMenu.tsx',
    ]) {
      const source = readFileSync(join(WEBUI, file), 'utf8');
      expect(source, file).toMatch(/barIcon(Button|Tone)Class\(/);
    }
  });
});
