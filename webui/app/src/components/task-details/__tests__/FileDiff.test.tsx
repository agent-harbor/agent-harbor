/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { FileDiff } from '../FileDiff';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

describe('FileDiff', () => {
  afterEach(() => cleanup());

  it('keeps long file paths from squeezing action buttons in narrow task details panels', () => {
    const longPath = 'crates/ah-vm-lifecycle/tests/manager_and_reconcile.rs';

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
      'load-full-file-crates-ah-vm-lifecycle-tests-manager-and-reconcile-rs',
    );
    const logPath = writeTestLog(
      'file-diff-long-path-layout',
      [
        `header_class=${header.className}`,
        `path_class=${path.className}`,
        `button_class=${loadFullFile.className}`,
      ].join('\n'),
    );

    expect(header.className, `log: ${logPath}`).toContain('flex-wrap');
    expect(path.className, `log: ${logPath}`).toContain('break-all');
    expect(path.getAttribute('title'), `log: ${logPath}`).toBe(longPath);
    expect(loadFullFile.className, `log: ${logPath}`).toContain('whitespace-nowrap');
  });
});
