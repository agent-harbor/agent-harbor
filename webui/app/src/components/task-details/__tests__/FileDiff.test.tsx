/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { cleanup, render, screen } from '@solidjs/testing-library';
import { Suspense } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { FileDiff } from '@agent-harbor/webui-shared/components/task-details/FileDiff';

vi.mock('@agent-harbor/webui-shared/lib/syntax-highlighter.js', () => ({
  languageFromPath: () => 'typescript',
  highlightLines: vi.fn(() => new Promise<string[]>(() => {})),
}));

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

describe('FileDiff', () => {
  afterEach(() => cleanup());

  it('keeps a long path on one header row, truncating its directory first, in narrow panels', () => {
    const longPath = '.ah/ah-lib-overlay/review-agents/fragments/Project-Instructions.md';

    render(() => (
      <div class="w-[28rem]">
        <FileDiff
          file={{
            path: longPath,
            status: 'modified',
            linesAdded: 45,
            linesRemoved: 0,
          }}
          index={0}
          totalFiles={1}
          onNavigate={() => undefined}
          onLoadFullFile={() => undefined}
          diffContent=""
        />
      </div>
    ));

    const header = screen.getByTestId('file-diff-header');
    const path = screen.getByTestId('file-diff-path');
    const loadFullFile = screen.getByTestId(
      'load-full-file--ah-ah-lib-overlay-review-agents-fragments-project-instructions-md',
    );
    const logPath = writeTestLog(
      'file-diff-long-path-layout',
      [
        `header_class=${header.className}`,
        `path_class=${path.className}`,
        `button_class=${loadFullFile.className}`,
      ].join('\n'),
    );

    // One row (RSB-57): a grid, never a wrapping flex row; the path never breaks.
    expect(header.className, `log: ${logPath}`).toContain('grid');
    expect(header.className, `log: ${logPath}`).not.toContain('flex-wrap');
    expect(path.className, `log: ${logPath}`).toContain('whitespace-nowrap');
    expect(path.className, `log: ${logPath}`).not.toContain('break-all');
    const [dir, name] = Array.from(path.children) as HTMLElement[];
    expect(dir?.className, `log: ${logPath}`).toContain('truncate');
    expect(dir?.textContent, `log: ${logPath}`).toBe('.ah/ah-lib-overlay/review-agents/fragments/');
    expect(name?.textContent, `log: ${logPath}`).toBe('Project-Instructions.md');
    expect(path.textContent, `log: ${logPath}`).toBe(longPath);
    expect(path.getAttribute('title'), `log: ${logPath}`).toBe(longPath);
    expect(loadFullFile.className, `log: ${logPath}`).toContain('btn-secondary');
    expect(loadFullFile.getAttribute('aria-label'), `log: ${logPath}`).toBe('Load Full File');
  });

  it('leaves a zero side out of the line counts', () => {
    render(() => (
      <FileDiff
        file={{ path: 'src/new.ts', status: 'added', linesAdded: 45, linesRemoved: 0 }}
        index={0}
        totalFiles={1}
        onNavigate={() => undefined}
        diffContent=""
      />
    ));
    const header = screen.getByTestId('file-diff-header');
    expect(header.textContent).toContain('+45');
    expect(header.textContent).not.toContain('−0');
  });

  it('renders raw diff lines without suspending while syntax highlighting is pending', () => {
    const logPath = writeTestLog(
      'file-diff-non-suspending-highlight',
      'expected=raw diff visible while highlighter promise remains pending\n',
    );

    const { container } = render(() => (
      <Suspense fallback={<div data-testid="outer-suspense">Suspended</div>}>
        <FileDiff
          file={{
            path: 'src/example.ts',
            status: 'modified',
            linesAdded: 1,
            linesRemoved: 1,
          }}
          index={0}
          totalFiles={1}
          onNavigate={() => undefined}
          diffContent={'@@ -1,1 +1,1 @@\n-const value = 0;\n+const value = 1;'}
        />
      </Suspense>
    ));

    expect(screen.queryByTestId('outer-suspense'), `log: ${logPath}`).toBeNull();
    expect(container.textContent, `log: ${logPath}`).toContain('const value = 0;');
    expect(container.textContent, `log: ${logPath}`).toContain('const value = 1;');
  });
});
