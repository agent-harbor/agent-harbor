/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { describe, expect, it } from 'vitest';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

describe('responsive app chrome', () => {
  it('keeps task monitoring chrome from forcing horizontal scroll on phones', () => {
    const navbarPath = resolve(process.cwd(), 'src/components/layout/Navbar.tsx');
    const executorPath = resolve(process.cwd(), 'src/components/layout/ExecutorSummary.tsx');
    const footerPath = resolve(process.cwd(), 'src/components/layout/Footer.tsx');
    const navbar = readFileSync(navbarPath, 'utf8');
    const executor = readFileSync(executorPath, 'utf8');
    const footer = readFileSync(footerPath, 'utf8');

    const logPath = writeTestLog(
      'responsive-app-chrome',
      [
        `navbar=${navbarPath}`,
        `executor=${executorPath}`,
        `footer=${footerPath}`,
        `navbar_is_page_top_bar=${navbar.includes('<PageTopBar')}`,
        `nav_uses_hamburger=${navbar.includes('<HamburgerMenu')}`,
        `executor_label_hides=${executor.includes('class="hidden sm:inline"')}`,
        `footer_one_row=${footer.includes('flex h-8 min-w-0 flex-none flex-nowrap items-center')}`,
        `footer_mobile_shortcuts_hidden=${footer.includes("props.pageBar ? 'lg:flex' : 'md:flex'")}`,
      ].join('\n'),
    );

    // The shell's one top bar (WUI-SH-3): one row whose crumbs truncate
    // (min-w-0) while its controls keep their size, so it never scrolls.
    expect(navbar, `log: ${logPath}`).toContain('<PageTopBar');
    // Destinations live in the hamburger menu, so the bar has no labels to hide (TDP-AREQ8).
    expect(navbar, `log: ${logPath}`).toContain('<HamburgerMenu');
    expect(executor, `log: ${logPath}`).toContain('class="hidden sm:inline"');
    // One row (the operator, 2026-11-19): it never wraps; the contextual
    // hints hide on phones, and beside a page's bar below lg.
    expect(footer, `log: ${logPath}`).toContain(
      'flex h-8 min-w-0 flex-none flex-nowrap items-center gap-x-4 overflow-hidden whitespace-nowrap',
    );
    expect(footer, `log: ${logPath}`).toContain('hidden flex-none flex-nowrap items-center');
    expect(footer, `log: ${logPath}`).toContain("props.pageBar ? 'lg:flex' : 'md:flex'");
    // Then New conversation, then All shortcuts: their display classes stand
    // alone (a `hidden` beside the button's default `inline-flex` would lose
    // in Tailwind 4's order, and nothing would drop).
    expect(footer, `log: ${logPath}`).toContain(
      "display={props.pageBar ? 'hidden md:inline-flex' : 'hidden sm:inline-flex'}",
    );
    expect(footer, `log: ${logPath}`).toContain(
      "display={props.pageBar ? 'hidden sm:inline-flex' : 'inline-flex'}",
    );
    expect(footer, `log: ${logPath}`).not.toMatch(/<ShortcutButton[^>]*class=\{[^}]*hidden/);
  });
});
