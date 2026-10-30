/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Reporter, TestResult, TestCase } from '@playwright/test/reporter';
import * as fs from 'fs';
import * as path from 'path';

class MinimalReporter implements Reporter {
  private logsDir = 'test-results/logs';
  private testCounter = 0;
  private passedCount = 0;
  private failedCount = 0;
  private skippedCount = 0;
  private timedOutCount = 0;
  private otherCount = 0;

  constructor() {
    // Ensure logs directory exists
    if (!fs.existsSync(this.logsDir)) {
      fs.mkdirSync(this.logsDir, { recursive: true });
    }
  }

  onBegin() {
    console.log('🧪 Running tests...');
  }

  onTestBegin(test: TestCase) {
    // Ensure logs directory exists
    if (!fs.existsSync(this.logsDir)) {
      fs.mkdirSync(this.logsDir, { recursive: true });
    }

    // Create unique log file for this test
    const timestamp = new Date().toISOString().replace(/[:.]/g, '-');
    const testId = `${timestamp}-${++this.testCounter}`;
    const logFile = path.join(this.logsDir, `${testId}.log`);

    // Store log file path in test object for later use
    (test as any)._logFile = logFile;

    // Start capturing output to file
    const logStream = fs.createWriteStream(logFile, { flags: 'a' });

    // Write test metadata to log file
    logStream.write(`[${new Date().toISOString()}] TEST_START: ${test.title}\n`);
    logStream.write(`[${new Date().toISOString()}] TEST_FILE: ${test.location.file}\n`);
    logStream.write(`[${new Date().toISOString()}] TEST_LINE: ${test.location.line}\n`);
    logStream.write(`[${new Date().toISOString()}] TEST_COLUMN: ${test.location.column}\n`);
    logStream.write(`[${new Date().toISOString()}] LOG_FILE: ${logFile}\n\n`);

    // Store log stream for later use
    (test as any)._logStream = logStream;

    // Store cleanup function
    (test as any)._cleanupConsole = () => {
      logStream.write(`\n[${new Date().toISOString()}] TEST_END\n`);
      logStream.end();
    };
  }

  onStdOut(chunk: string | Buffer, test?: TestCase) {
    if (test && (test as any)._logToFile) {
      (test as any)._logToFile('STDOUT', chunk.toString());
    }
  }

  onStdErr(chunk: string | Buffer, test?: TestCase) {
    if (test && (test as any)._logToFile) {
      (test as any)._logToFile('STDERR', chunk.toString());
    }
  }

  onTestEnd(test: TestCase, result: TestResult) {
    const logFile = (test as any)._logFile;
    const logToFile = (test as any)._logToFile;
    const cleanupConsole = (test as any)._cleanupConsole;

    // Log test result to file
    if (logToFile) {
      logToFile('RESULT', `Test ${result.status}`);
      if (result.duration) {
        logToFile('DURATION', `${result.duration}ms`);
      }
      if (result.error) {
        logToFile('ERROR', result.error.message);
        logToFile('ERROR_STACK', result.error.stack || 'No stack trace');
      }
    }

    // Restore console
    if (cleanupConsole) {
      cleanupConsole();
    }

    // Get log file stats
    let fileSize = 0;
    try {
      const stats = fs.statSync(logFile);
      fileSize = stats.size;
    } catch {
      // File might not exist or be accessible
    }

    if (result.status === 'passed') {
      // On success: minimal output (just a checkmark)
      process.stdout.write('✅');
      this.passedCount++;
    } else if (
      result.status === 'failed' ||
      result.status === 'timedOut' ||
      result.status === 'interrupted'
    ) {
      // On failure/timeout/interrupt: show minimal info with log file path and size
      const relativePath = path.relative(process.cwd(), logFile);
      const sizeKB = (fileSize / 1024).toFixed(1);
      const statusIcon = result.status === 'timedOut' ? '⏱️' : '❌';
      console.log(`\n${statusIcon} ${test.title}`);
      console.log(`   📄 Log: ${relativePath} (${sizeKB} KB)`);

      // Show error details briefly
      if (result.error) {
        const firstLine = (result.error.message ?? '').split('\n')[0] ?? '';
        const errorMsg =
          result.status === 'timedOut' ? `Timeout: ${firstLine}` : `Error: ${firstLine}`;
        console.log(`   💥 ${errorMsg}`);
      }
      if (result.status === 'timedOut') {
        this.timedOutCount++;
      } else if (result.status === 'interrupted') {
        this.otherCount++;
      } else {
        this.failedCount++;
      }
    } else if (result.status === 'skipped') {
      process.stdout.write('⏭️');
      this.skippedCount++;
    } else {
      // Unknown status - show it so we don't miss anything
      process.stdout.write(`[${result.status}]`);
      this.otherCount++;
    }
  }

  // `undefined`, not `void`: `void` in a union is meaningless to the type
  // system and `@typescript-eslint/no-invalid-void-type` rejects it. The
  // one `return` below yields `{ status: 'failed' }` and every other path
  // falls off the end, which an async function resolves as `undefined` --
  // so this is what the function already did, spelled correctly, and it is
  // still assignable to Playwright's `Reporter.onEnd`.
  async onEnd(): Promise<undefined | { status: 'failed' }> {
    const total =
      this.passedCount +
      this.failedCount +
      this.skippedCount +
      this.timedOutCount +
      this.otherCount;
    console.log('\n\n📊 Test Summary:');
    console.log(`   Total: ${total} tests`);
    console.log(`   ✅ Passed: ${this.passedCount}`);
    if (this.failedCount > 0) {
      console.log(`   ❌ Failed: ${this.failedCount}`);
    }
    if (this.timedOutCount > 0) {
      console.log(`   ⏱️  Timed out: ${this.timedOutCount}`);
    }
    if (this.skippedCount > 0) {
      console.log(`   ⏭️  Skipped: ${this.skippedCount}`);
    }
    if (this.otherCount > 0) {
      console.log(`   🔶 Other: ${this.otherCount}`);
    }
    console.log(`   📁 All logs saved to: ${this.logsDir}`);
    if (this.passedCount + this.failedCount + this.timedOutCount + this.otherCount === 0) {
      console.error('No tests ran: every selected test was skipped (or the selection was empty).');
      return { status: 'failed' };
    }
    if (this.failedCount > 0 || this.timedOutCount > 0) {
      console.log('   🔍 Failed/timed out test logs contain full error details and stack traces');
    }
  }
}

export default MinimalReporter;
