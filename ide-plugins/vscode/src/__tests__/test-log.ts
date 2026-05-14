/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs/promises';
import path from 'node:path';

export interface TestLog {
  path: string;
  append(message: string): Promise<void>;
}

export async function withTestLog(
  testName: string,
  run: (log: TestLog) => Promise<void> | void,
): Promise<void> {
  const dir = path.join(process.cwd(), 'test-results', 'unit');
  await fs.mkdir(dir, { recursive: true });
  const safeName = testName.replace(/[^a-zA-Z0-9._-]/g, '-');
  const logPath = path.join(dir, `${safeName}-${process.pid}-${Date.now()}.log`);
  const log: TestLog = {
    path: logPath,
    append: async (message: string) => {
      await fs.appendFile(logPath, `${new Date().toISOString()} ${message}\n`);
    },
  };

  await log.append(`START ${testName}`);
  try {
    await run(log);
    await log.append(`PASS ${testName}`);
  } catch (error) {
    await log.append(`FAIL ${testName}: ${error instanceof Error ? error.stack : String(error)}`);
    const stat = await fs.stat(logPath);
    throw new Error(`Test log: ${logPath} (${stat.size} bytes)`, { cause: error });
  }
}
