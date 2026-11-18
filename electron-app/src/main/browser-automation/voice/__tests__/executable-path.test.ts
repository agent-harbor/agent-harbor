/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests of findExecutable (../executable-path.ts) against real
 * directories and files in a temporary directory; nothing is mocked.
 */

import { test, expect } from '@playwright/test';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'fs';
import { tmpdir } from 'os';
import { delimiter, join } from 'path';
import { findExecutable } from '../executable-path.js';

test.describe('findExecutable', () => {
  test.skip(process.platform === 'win32', 'POSIX permissions and PATH search');

  let dir: string;
  test.beforeAll(() => {
    dir = mkdtempSync(join(tmpdir(), 'ah-exec-path-'));
    for (const d of ['a', 'b', 'c']) mkdirSync(join(dir, d));
    // b has a non-executable file of the name, c the executable one.
    writeFileSync(join(dir, 'b', 'tool'), '');
    chmodSync(join(dir, 'b', 'tool'), 0o644);
    writeFileSync(join(dir, 'c', 'tool'), '#!/bin/sh\n');
    chmodSync(join(dir, 'c', 'tool'), 0o755);
    mkdirSync(join(dir, 'a', 'tool')); // a directory of the name
  });
  test.afterAll(() => {
    if (dir) rmSync(dir, { recursive: true, force: true });
  });

  test('returns the first executable file in PATH order', () => {
    const path = ['', join(dir, 'missing'), join(dir, 'a'), join(dir, 'b'), join(dir, 'c')].join(
      delimiter,
    );
    expect(findExecutable('tool', path)).toBe(join(dir, 'c', 'tool'));
    expect(findExecutable('absent', path)).toBeNull();
  });

  test('a path, or any name on Windows, is returned as given', () => {
    expect(findExecutable('/usr/bin/x', '')).toBe('/usr/bin/x');
    expect(findExecutable('./x', '')).toBe('./x');
    expect(findExecutable('sqlite3', '', 'win32')).toBe('sqlite3');
  });
});
