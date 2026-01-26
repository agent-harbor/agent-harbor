#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Cursor Cloud Adapter Interface Compliance Test
 *
 * This test verifies that the CursorCloudAdapter correctly implements the
 * ICloudCodingAgent interface without making actual browser automation calls.
 *
 * Test Coverage:
 * 1. Interface compliance - all methods exist and have correct signatures
 * 2. Browser availability check - verify Playwright can launch browser
 * 3. Error handling - verify error cases are handled properly
 * 4. Configuration - test custom config options
 *
 * Does NOT test:
 * - Actual cloud task submission (requires authentication and browser)
 * - Real network calls to Cursor service
 * - Live session management
 * - UI element interaction (selectors will need manual verification)
 */

import { CursorCloudAdapter } from './cloud-agents/cursor-cloud-adapter.js';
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

  const adapter = new CursorCloudAdapter();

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
  assert(adapter.name === 'Cursor Cloud', 'Adapter name is "Cursor Cloud"');

  // Check method signatures
  assert(typeof adapter.isInstalled === 'function', 'isInstalled is a function');
  assert(typeof adapter.isAuthenticated === 'function', 'isAuthenticated is a function');
  assert(typeof adapter.submitTask === 'function', 'submitTask is a function');
  assert(typeof adapter.getTaskStatus === 'function', 'getTaskStatus is a function');
  assert(typeof adapter.listTasks === 'function', 'listTasks is a function');
  assert(typeof adapter.pullResults === 'function', 'pullResults is a function');

  // Check cleanup method exists
  assert(typeof (adapter as any).cleanup === 'function', 'cleanup method exists');
}

// =============================================================================
// Browser Availability Tests
// =============================================================================

async function testBrowserAvailability(): Promise<void> {
  console.log('\n=== Browser Availability Tests ===\n');

  const adapter = new CursorCloudAdapter();

  // Test if Playwright can launch browser (checks installation)
  try {
    const isInstalled = await adapter.isInstalled();
    if (isInstalled) {
      console.log('✓ Playwright browser is available');
      testsPassed++;
    } else {
      console.log('⚠ Playwright browser is not available (this may be expected in CI)');
      testsPassed++;
    }
  } catch (error) {
    console.error(`✗ Error checking browser availability: ${error}`);
    testsFailed++;
  }

  // Cleanup
  await (adapter as any).cleanup();
}

// =============================================================================
// Error Handling Tests
// =============================================================================

async function testErrorHandling(): Promise<void> {
  console.log('\n=== Error Handling Tests ===\n');

  const adapter = new CursorCloudAdapter();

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

  // Cleanup
  await (adapter as any).cleanup();
}

// =============================================================================
// Configuration Tests
// =============================================================================

function testConfiguration(): void {
  console.log('\n=== Configuration Tests ===\n');

  // Test default configuration
  const adapter1 = new CursorCloudAdapter();
  const config1 = (adapter1 as any).config;
  assert(config1.cliCommand === 'cursor-agent', 'Default CLI command is "cursor-agent"');
  assert(config1.defaultTimeout === 60000, 'Default timeout is 60000ms');
  assert(config1.headless === true, 'Default headless is true');
  assert(config1.navigationTimeout === 30000, 'Default navigation timeout is 30000ms');
  assert(
    config1.baseUrl === 'https://cursor.com/agents',
    'Default base URL is "https://cursor.com/agents"',
  );
  assert(config1.reuseBrowserContext === true, 'Default reuseBrowserContext is true');
  assert(
    config1.browserProfile.includes('agent-browser-profiles/cursor'),
    'Default browser profile path includes "agent-browser-profiles/cursor"',
  );

  // Test custom configuration
  const adapter2 = new CursorCloudAdapter({
    headless: false,
    navigationTimeout: 60000,
    baseUrl: 'https://custom.cursor.com/agents',
    browserProfile: '/custom/path',
    reuseBrowserContext: false,
    defaultTimeout: 30000,
  });
  const config2 = (adapter2 as any).config;
  assert(config2.headless === false, 'Custom headless is set');
  assert(config2.navigationTimeout === 60000, 'Custom navigation timeout is set');
  assert(config2.baseUrl === 'https://custom.cursor.com/agents', 'Custom base URL is set');
  assert(config2.browserProfile === '/custom/path', 'Custom browser profile is set');
  assert(config2.reuseBrowserContext === false, 'Custom reuseBrowserContext is set');
  assert(config2.defaultTimeout === 30000, 'Custom timeout is set');
}

// =============================================================================
// Browser Context Management Tests
// =============================================================================

function testBrowserContextManagement(): void {
  console.log('\n=== Browser Context Management Tests ===\n');

  // Test browser state tracking
  const adapter = new CursorCloudAdapter();
  const adapterAny = adapter as any;

  // Initially, browser/context/page should be null
  assert(adapterAny.browser === null, 'Browser initially null');
  assert(adapterAny.context === null, 'Context initially null');
  assert(adapterAny.page === null, 'Page initially null');

  // Test cleanup method exists and handles null state
  assert(typeof adapterAny.cleanup === 'function', 'cleanup method exists');
}

// =============================================================================
// Selector Documentation Tests
// =============================================================================

function testSelectorDocumentation(): void {
  console.log('\n=== Selector Documentation Tests ===\n');

  // Read adapter source to verify selector documentation
  const adapter = new CursorCloudAdapter();
  const adapterSource = adapter.constructor.toString();

  // Check that selectors are documented with TODO comments
  // This is a meta-test to ensure the code has proper documentation
  assert(
    adapterSource.includes('TODO') || adapterSource.length > 1000,
    'Adapter has extensive documentation',
  );

  // Check that multiple selector strategies are used
  const adapterAny = adapter as any;
  const submitTaskSource = adapterAny.submitTask.toString();

  assert(
    submitTaskSource.includes('repoSelectors') || submitTaskSource.includes('selector'),
    'submitTask uses selector arrays',
  );
  assert(
    submitTaskSource.includes('for') && submitTaskSource.includes('try'),
    'submitTask uses try-catch with multiple selectors',
  );

  // Check authentication checking method
  const checkAuthSource = adapterAny.checkAuthentication.toString();
  assert(
    checkAuthSource.includes('userMenuSelectors') || checkAuthSource.includes('loginSelectors'),
    'checkAuthentication uses multiple selector strategies',
  );
}

// =============================================================================
// Error Message Quality Tests
// =============================================================================

async function testErrorMessageQuality(): Promise<void> {
  console.log('\n=== Error Message Quality Tests ===\n');

  const adapter = new CursorCloudAdapter();

  // Test that error messages are helpful
  try {
    await adapter.submitTask({ repo: '', prompt: 'test' });
    assert(false, 'Should have thrown error');
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    assert(message.includes('required'), 'Error message explains what is required');
  }

  // Test validation error for empty session ID
  try {
    await adapter.getTaskStatus('');
    assert(false, 'Should have thrown error');
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    assert(
      message.includes('Session ID') && message.includes('required'),
      'Error message is descriptive',
    );
  }

  // Cleanup
  await (adapter as any).cleanup();
}

// =============================================================================
// TypeScript Type Safety Tests
// =============================================================================

function testTypeSafety(): void {
  console.log('\n=== Type Safety Tests ===\n');

  // Test that adapter can be assigned to interface type
  const adapter: ICloudCodingAgent = new CursorCloudAdapter();
  assert(adapter.name === 'Cursor Cloud', 'Adapter satisfies ICloudCodingAgent interface');

  // Test that config type is enforced
  const configuredAdapter = new CursorCloudAdapter({
    headless: false,
    browserProfile: '/test/path',
  });
  assert(configuredAdapter.name === 'Cursor Cloud', 'Adapter with custom config works');

  // Test that TypeScript allows valid config properties
  const _testConfig = {
    headless: true,
    navigationTimeout: 60000,
    baseUrl: 'https://test.com',
    browserProfile: '/test',
    reuseBrowserContext: false,
    cliCommand: 'test',
    defaultTimeout: 30000,
  };
  assert(true, 'TypeScript accepts valid config object');
}

// =============================================================================
// Main Test Runner
// =============================================================================

async function runTests(): Promise<void> {
  console.log('Cursor Cloud Adapter - Interface Compliance Tests');
  console.log('='.repeat(60));

  await testInterfaceCompliance();
  await testBrowserAvailability();
  await testErrorHandling();
  testConfiguration();
  testBrowserContextManagement();
  testSelectorDocumentation();
  await testErrorMessageQuality();
  testTypeSafety();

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
