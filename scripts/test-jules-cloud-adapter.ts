#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Jules Cloud Adapter Interface Compliance Test
 *
 * This test verifies that the JulesCloudAdapter correctly implements the
 * ICloudCodingAgent interface without making actual cloud API calls.
 *
 * Test Coverage:
 * 1. Interface compliance - all methods exist and have correct signatures
 * 2. CLI detection - check if jules CLI is installed
 * 3. Error handling - verify error cases are handled properly
 * 4. Output parsing - test parsing logic with sample outputs
 *
 * Does NOT test:
 * - Actual cloud task submission (requires authentication)
 * - Real network calls to Jules service
 * - Live session management
 */

import { JulesCloudAdapter } from './cloud-agents/jules-cloud-adapter.js';
import type { ICloudCodingAgent } from './cloud-coding-interfaces.js';

// Test helpers
let testsPassed = 0;
let testsFailed = 0;

function assert(condition: boolean, message: string): void {
  if (condition) {
    console.log(`✓ ${message}`);
    testsPassed++;
  } else {
    console.error(`✗ ${message}`);
    testsFailed++;
  }
}

async function assertRejects(
  fn: () => Promise<any>,
  expectedError: string,
  message: string,
): Promise<void> {
  try {
    await fn();
    console.error(`✗ ${message} (expected error but none was thrown)`);
    testsFailed++;
  } catch (error) {
    const errorMsg = error instanceof Error ? error.message : String(error);
    if (errorMsg.includes(expectedError)) {
      console.log(`✓ ${message}`);
      testsPassed++;
    } else {
      console.error(`✗ ${message} (wrong error: ${errorMsg})`);
      testsFailed++;
    }
  }
}

// =============================================================================
// Interface Compliance Tests
// =============================================================================

async function testInterfaceCompliance(): Promise<void> {
  console.log('\n=== Interface Compliance Tests ===\n');

  const adapter = new JulesCloudAdapter();

  // Check that adapter implements ICloudCodingAgent
  const interfaceMethods: (keyof ICloudCodingAgent)[] = [
    'name',
    'isInstalled',
    'isAuthenticated',
    'submitTask',
    'getTaskStatus',
    'listTasks',
    'pullResults',
  ];

  for (const method of interfaceMethods) {
    const exists = method in adapter;
    assert(exists, `Adapter has ${String(method)} method/property`);
  }

  // Check name property
  assert(adapter.name === 'Jules', 'Adapter name is "Jules"');

  // Check method signatures (type checking at compile time, runtime check for existence)
  assert(typeof adapter.isInstalled === 'function', 'isInstalled is a function');
  assert(typeof adapter.isAuthenticated === 'function', 'isAuthenticated is a function');
  assert(typeof adapter.submitTask === 'function', 'submitTask is a function');
  assert(typeof adapter.getTaskStatus === 'function', 'getTaskStatus is a function');
  assert(typeof adapter.listTasks === 'function', 'listTasks is a function');
  assert(typeof adapter.pullResults === 'function', 'pullResults is a function');
}

// =============================================================================
// CLI Detection Tests
// =============================================================================

async function testCliDetection(): Promise<void> {
  console.log('\n=== CLI Detection Tests ===\n');

  const adapter = new JulesCloudAdapter();

  // Test CLI detection (will actually check if jules is installed)
  try {
    const isInstalled = await adapter.isInstalled();
    if (isInstalled) {
      console.log('✓ Jules CLI is installed');
      testsPassed++;

      // If installed, check authentication
      const isAuthenticated = await adapter.isAuthenticated();
      if (isAuthenticated) {
        console.log('✓ Jules CLI is authenticated');
      } else {
        console.log('⚠ Jules CLI is installed but not authenticated');
      }
      testsPassed++;
    } else {
      console.log('⚠ Jules CLI is not installed (this is expected for most environments)');
      testsPassed++;
    }
  } catch (error) {
    console.error(`✗ Error checking CLI installation: ${error}`);
    testsFailed++;
  }
}

// =============================================================================
// Error Handling Tests
// =============================================================================

async function testErrorHandling(): Promise<void> {
  console.log('\n=== Error Handling Tests ===\n');

  const adapter = new JulesCloudAdapter();

  // Test submitTask with missing repo
  await assertRejects(
    () => adapter.submitTask({ repo: '', prompt: 'test task' }),
    'Repository name is required',
    'submitTask rejects with missing repo',
  );

  // Test submitTask with missing prompt
  await assertRejects(
    () => adapter.submitTask({ repo: 'test/repo', prompt: '' }),
    'Task prompt is required',
    'submitTask rejects with missing prompt',
  );

  // Test getTaskStatus with missing session ID
  await assertRejects(
    () => adapter.getTaskStatus(''),
    'Session ID is required',
    'getTaskStatus rejects with missing session ID',
  );

  // Test pullResults with missing session ID
  await assertRejects(
    () => adapter.pullResults(''),
    'Session ID is required',
    'pullResults rejects with missing session ID',
  );
}

// =============================================================================
// Output Parsing Tests
// =============================================================================

function testOutputParsing(): void {
  console.log('\n=== Output Parsing Tests ===\n');

  const adapter = new JulesCloudAdapter();

  // Access private parsing methods via type assertion
  const adapterAny = adapter as any;

  // Test session ID parsing
  const sessionOutput1 = 'Session created: ses_abc123\nRepository: test/repo';
  const sessionId1 = adapterAny.parseSessionId(sessionOutput1);
  assert(sessionId1 === 'ses_abc123', 'Parses session ID from "Session created:" format');

  const sessionOutput2 = 'Session: ses_xyz789\nStatus: Running';
  const sessionId2 = adapterAny.parseSessionId(sessionOutput2);
  assert(sessionId2 === 'ses_xyz789', 'Parses session ID from "Session:" format');

  // Test status parsing
  const statusOutputQueued = 'Status: Queued\nWaiting to start...';
  const statusQueued = adapterAny.parseStatus(statusOutputQueued);
  assert(statusQueued === 'queued', 'Parses "queued" status');

  const statusOutputRunning = 'Status: Running\nExecuting in VM...';
  const statusRunning = adapterAny.parseStatus(statusOutputRunning);
  assert(statusRunning === 'running', 'Parses "running" status');

  const statusOutputCompleted = 'Status: Completed\nPR created successfully';
  const statusCompleted = adapterAny.parseStatus(statusOutputCompleted);
  assert(statusCompleted === 'completed', 'Parses "completed" status');

  const statusOutputFailed = 'Status: Failed\nError: Tests failed';
  const statusFailed = adapterAny.parseStatus(statusOutputFailed);
  assert(statusFailed === 'failed', 'Parses "failed" status');

  // Test repo parsing
  const repoOutput = 'Repository: zah/dotfiles-vim\nBranch: jules-ses_abc';
  const repo = adapterAny.parseRepo(repoOutput);
  assert(repo === 'zah/dotfiles-vim', 'Parses repository name');

  // Test branch parsing
  const branchOutput = 'Branch: jules-ses_abc123\nStatus: Running';
  const branch = adapterAny.parseBranch(branchOutput);
  assert(branch === 'jules-ses_abc123', 'Parses branch name');

  // Test PR URL parsing
  const prOutput = 'Pull Request: https://github.com/zah/dotfiles-vim/pull/42\nStatus: Merged';
  const prUrl = adapterAny.parsePrUrl(prOutput);
  assert(prUrl === 'https://github.com/zah/dotfiles-vim/pull/42', 'Parses PR URL');

  // Test PR URL parsing (inline format)
  const prOutput2 = 'Created PR: https://github.com/user/repo/pull/123';
  const prUrl2 = adapterAny.parsePrUrl(prOutput2);
  assert(prUrl2 === 'https://github.com/user/repo/pull/123', 'Parses inline PR URL');

  // Test progress parsing
  const progressOutput = 'Progress: Running tests in VM...\nStatus: Running';
  const progress = adapterAny.parseProgress(progressOutput);
  assert(progress === 'Running tests in VM...', 'Parses progress message');

  // Test error parsing
  const errorOutput = 'Error: Tests failed with exit code 1\nStatus: Failed';
  const error = adapterAny.parseError(errorOutput);
  assert(error === 'Tests failed with exit code 1', 'Parses error message');

  // Test changes parsing
  const changesOutput = 'Changes: Added vim-plug plugin manager\nFiles: .vimrc';
  const changes = adapterAny.parseChanges(changesOutput);
  assert(changes === 'Added vim-plug plugin manager', 'Parses changes summary');

  // Test files modified parsing
  const filesOutput = 'Files modified: .vimrc, plugins.vim, README.md\n';
  const files = adapterAny.parseFilesModified(filesOutput);
  assert(files && files.length === 3 && files[0] === '.vimrc', 'Parses files modified list');

  // Test task list parsing (table format)
  const listOutput = `
Session          Repository           Status      Branch
ses_abc123       zah/dotfiles-vim     Running     jules-ses_abc123
ses_def456       torvalds/linux       Completed   jules-ses_def456
  `.trim();
  const tasks = adapterAny.parseTaskList(listOutput);

  // Improved debugging output for task list parsing failures
  if (tasks.length === 0) {
    console.error('❌ Task list parsing failed: tasks array is empty');
    console.error('   Input:', listOutput);
    console.error('   Parsed:', JSON.stringify(tasks, null, 2));
    testsFailed++;
    // Don't exit early - let all assertions run to see full picture
  }

  assert(tasks.length === 2, 'Parses task list with 2 entries');

  // Only access tasks[0] if it exists
  if (tasks.length > 0) {
    assert(tasks[0].sessionId === 'ses_abc123', 'First task has correct session ID');
    assert(tasks[0].repo === 'zah/dotfiles-vim', 'First task has correct repo');
    assert(tasks[0].status === 'running', 'First task has correct status');
    assert(tasks[0].branch === 'jules-ses_abc123', 'First task has correct branch');
  } else {
    // Mark these as failed since we can't test them
    console.error('✗ First task has correct session ID (no tasks parsed)');
    console.error('✗ First task has correct repo (no tasks parsed)');
    console.error('✗ First task has correct status (no tasks parsed)');
    console.error('✗ First task has correct branch (no tasks parsed)');
    testsFailed += 4;
  }

  // Only access tasks[1] if it exists
  if (tasks.length > 1) {
    assert(tasks[1].sessionId === 'ses_def456', 'Second task has correct session ID');
  } else {
    console.error(
      '✗ Second task has correct session ID (only parsed ' + tasks.length + ' task(s))',
    );
    testsFailed++;
  }

  // Test empty task list
  const emptyListOutput = 'No sessions found';
  const emptyTasks = adapterAny.parseTaskList(emptyListOutput);
  assert(emptyTasks.length === 0, 'Parses empty task list');
}

// =============================================================================
// Configuration Tests
// =============================================================================

function testConfiguration(): void {
  console.log('\n=== Configuration Tests ===\n');

  // Test default configuration
  const adapter1 = new JulesCloudAdapter();
  const config1 = (adapter1 as any).config;
  assert(config1.cliCommand === 'jules', 'Default CLI command is "jules"');
  assert(config1.defaultTimeout === 60000, 'Default timeout is 60000ms');

  // Test custom configuration
  const adapter2 = new JulesCloudAdapter({
    cliCommand: 'custom-jules',
    defaultTimeout: 30000,
    defaultRepo: 'test/repo',
  });
  const config2 = (adapter2 as any).config;
  assert(config2.cliCommand === 'custom-jules', 'Custom CLI command is set');
  assert(config2.defaultTimeout === 30000, 'Custom timeout is set');
  assert(config2.defaultRepo === 'test/repo', 'Custom default repo is set');
}

// =============================================================================
// Main Test Runner
// =============================================================================

async function runTests(): Promise<void> {
  console.log('Jules Cloud Adapter - Interface Compliance Tests');
  console.log('='.repeat(60));

  await testInterfaceCompliance();
  await testCliDetection();
  await testErrorHandling();
  testOutputParsing();
  testConfiguration();

  console.log('\n' + '='.repeat(60));
  console.log(`Tests passed: ${testsPassed}`);
  console.log(`Tests failed: ${testsFailed}`);
  console.log('='.repeat(60));

  if (testsFailed > 0) {
    process.exit(1);
  }
}

// Run tests
runTests().catch(error => {
  console.error('Test runner error:', error);
  process.exit(1);
});
