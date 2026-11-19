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
        `navbar_wraps=${navbar.includes('flex flex-wrap items-center gap-2')}`,
        `nav_uses_hamburger=${navbar.includes('<HamburgerMenu')}`,
        `executor_label_hides=${executor.includes('hidden text-gray-300 sm:inline')}`,
        `footer_one_row=${footer.includes('grid h-8 min-w-0 flex-none grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)]')}`,
        `footer_mobile_shortcuts_hidden=${footer.includes("props.pageBar ? 'lg:flex' : 'sm:flex'")}`,
      ].join('\n'),
    );

    expect(navbar, `log: ${logPath}`).toContain('flex flex-wrap items-center gap-2');
    expect(navbar, `log: ${logPath}`).toContain('ml-auto flex min-w-0 flex-wrap');
    // Destinations live in the hamburger menu, so the bar has no labels to hide (TDP-AREQ8).
    expect(navbar, `log: ${logPath}`).toContain('<HamburgerMenu');
    expect(executor, `log: ${logPath}`).toContain('hidden text-gray-300 sm:inline');
    // One row of three groups (the operator, 2026-11-19): it never wraps; the
    // shortcuts hide on phones, and beside a page's bar below lg.
    expect(footer, `log: ${logPath}`).toContain(
      'grid h-8 min-w-0 flex-none grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)]',
    );
    expect(footer, `log: ${logPath}`).toContain('hidden flex-none flex-nowrap justify-center');
    expect(footer, `log: ${logPath}`).toContain("props.pageBar ? 'lg:flex' : 'sm:flex'");
  });
});
