#!/usr/bin/env npx ts-node --esm
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Test script for legacy export migration
 *
 * This script creates a test environment with sample legacy exports,
 * runs the migration tool, and verifies the results.
 *
 * Test scenarios:
 * 1. Valid legacy export -> successful migration
 * 2. Legacy export already in Maildir -> skipped
 * 3. Malformed JSON -> failed with error
 * 4. Missing required fields -> failed with error
 * 5. Dry-run mode -> no files modified
 * 6. Remove legacy mode -> legacy files deleted
 *
 * Usage:
 *   npx ts-node scripts/test-legacy-migration.ts
 */

import * as fs from 'fs';
import * as path from 'path';
import * as os from 'os';
import { migrateLegacyExports, type MigrationOptions } from './migrate-legacy-exports.js';

// =============================================================================
// Test Setup
// =============================================================================

/**
 * Create a temporary test directory
 *
 * @returns Path to temporary directory
 */
function createTestDir(): string {
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'legacy-migration-test-'));
  console.log(`Test directory: ${tempDir}`);
  return tempDir;
}

/**
 * Create a sample legacy export file
 *
 * @param testDir - Test directory path
 * @param service - Service name
 * @param chatId - Chat ID
 * @param title - Chat title
 * @param valid - Whether to create a valid export (false = malformed)
 * @param missingField - Field to omit (for validation testing)
 * @returns Path to created file
 */
function createLegacyExport(
  testDir: string,
  service: string,
  chatId: string,
  title: string,
  valid: boolean = true,
  missingField?: string,
): string {
  const sanitizedTitle = title.toLowerCase().replace(/\s+/g, '-');
  const filename = `${service}_${chatId}_${sanitizedTitle}.json`;
  const filepath = path.join(testDir, filename);

  if (!valid) {
    // Create malformed JSON
    fs.writeFileSync(filepath, '{ invalid json ');
    return filepath;
  }

  // Create valid export with optional missing field
  const exportData: any = {
    metadata: {
      chatId,
      url: `https://${service}.com/chat/${chatId}`,
      title,
      service,
      exportedAt: new Date().toISOString(),
      messageCount: 2,
    },
    messages: [
      {
        role: 'user',
        content: 'Test message from user',
        timestamp: new Date().toISOString(),
      },
      {
        role: 'assistant',
        content: 'Test response from assistant',
        timestamp: new Date().toISOString(),
      },
    ],
  };

  // Remove field for validation testing
  if (missingField === 'metadata') {
    delete exportData.metadata;
  } else if (missingField === 'messages') {
    delete exportData.messages;
  } else if (missingField === 'chatId') {
    delete exportData.metadata.chatId;
  } else if (missingField === 'service') {
    delete exportData.metadata.service;
  }

  fs.writeFileSync(filepath, JSON.stringify(exportData, null, 2));
  return filepath;
}

/**
 * Create a chat in Maildir format (to test duplicate detection)
 *
 * @param testDir - Test directory path
 * @param service - Service name
 * @param chatId - Chat ID
 */
function createMaildirExport(testDir: string, service: string, chatId: string): void {
  const curDir = path.join(testDir, service, 'cur');
  fs.mkdirSync(curDir, { recursive: true });

  const filename = `${Date.now()}.${chatId.replace(/[/:]/g, '_')}.${service}`;
  const filepath = path.join(curDir, filename);

  const exportData = {
    metadata: {
      chatId,
      url: `https://${service}.com/chat/${chatId}`,
      title: 'Already Migrated',
      service,
      discoveredAt: new Date().toISOString(),
      exportedAt: new Date().toISOString(),
      messageCount: 1,
    },
    messages: [
      {
        role: 'user',
        content: 'This chat is already in Maildir',
      },
    ],
  };

  fs.writeFileSync(filepath, JSON.stringify(exportData, null, 2));
}

/**
 * Clean up test directory
 *
 * @param testDir - Test directory path
 */
function cleanupTestDir(testDir: string): void {
  fs.rmSync(testDir, { recursive: true, force: true });
  console.log(`Cleaned up test directory: ${testDir}`);
}

// =============================================================================
// Test Cases
// =============================================================================

/**
 * Test Case 1: Valid legacy export -> successful migration
 */
function testValidMigration(testDir: string): boolean {
  console.log('\n=== Test 1: Valid Migration ===');

  // Create test export
  createLegacyExport(testDir, 'testservice', 'chat-001', 'Test Chat 1');

  // Run migration
  const options: MigrationOptions = {
    service: 'testservice',
    exportsBase: testDir,
    dryRun: false,
    removeLegacy: false,
    verbose: false,
  };

  const stats = migrateLegacyExports(options);

  // Verify results
  const success =
    stats.total === 1 && stats.migrated === 1 && stats.skipped === 0 && stats.failed === 0;

  if (success) {
    // Check that file exists in cur/
    const curDir = path.join(testDir, 'testservice', 'cur');
    const files = fs.readdirSync(curDir);
    const foundFile = files.some(f => f.includes('chat-001'));

    if (foundFile) {
      console.log('✓ Test passed: File migrated to cur/');
      return true;
    } else {
      console.log('✗ Test failed: File not found in cur/');
      return false;
    }
  } else {
    console.log(`✗ Test failed: Expected 1 migrated, got ${stats.migrated}`);
    return false;
  }
}

/**
 * Test Case 2: Legacy export already in Maildir -> skipped
 */
function testDuplicateSkip(testDir: string): boolean {
  console.log('\n=== Test 2: Duplicate Skip ===');

  const chatId = 'chat-002';

  // Create legacy export
  createLegacyExport(testDir, 'testservice', chatId, 'Test Chat 2');

  // Create same chat in Maildir
  createMaildirExport(testDir, 'testservice', chatId);

  // Run migration
  const options: MigrationOptions = {
    service: 'testservice',
    exportsBase: testDir,
    dryRun: false,
    removeLegacy: false,
    verbose: false,
  };

  const stats = migrateLegacyExports(options);

  // Verify results
  const success =
    stats.total === 1 && stats.migrated === 0 && stats.skipped === 1 && stats.failed === 0;

  if (success) {
    console.log('✓ Test passed: Duplicate correctly skipped');
    return true;
  } else {
    console.log(`✗ Test failed: Expected 1 skipped, got ${stats.skipped}`);
    return false;
  }
}

/**
 * Test Case 3: Malformed JSON -> failed with error
 */
function testMalformedJson(testDir: string): boolean {
  console.log('\n=== Test 3: Malformed JSON ===');

  // Create malformed export
  createLegacyExport(testDir, 'testservice', 'chat-003', 'Test Chat 3', false);

  // Run migration
  const options: MigrationOptions = {
    service: 'testservice',
    exportsBase: testDir,
    dryRun: false,
    removeLegacy: false,
    verbose: false,
  };

  const stats = migrateLegacyExports(options);

  // Verify results
  const success =
    stats.total === 1 && stats.migrated === 0 && stats.skipped === 0 && stats.failed === 1;

  if (success) {
    console.log('✓ Test passed: Malformed JSON correctly rejected');
    return true;
  } else {
    console.log(`✗ Test failed: Expected 1 failed, got ${stats.failed}`);
    return false;
  }
}

/**
 * Test Case 4: Missing required fields -> failed with error
 */
function testMissingFields(testDir: string): boolean {
  console.log('\n=== Test 4: Missing Required Fields ===');

  // Create exports with missing fields
  createLegacyExport(testDir, 'testservice', 'chat-004a', 'Missing Metadata', true, 'metadata');
  createLegacyExport(testDir, 'testservice', 'chat-004b', 'Missing Messages', true, 'messages');
  createLegacyExport(testDir, 'testservice', 'chat-004c', 'Missing ChatId', true, 'chatId');

  // Run migration
  const options: MigrationOptions = {
    service: 'testservice',
    exportsBase: testDir,
    dryRun: false,
    removeLegacy: false,
    verbose: false,
  };

  const stats = migrateLegacyExports(options);

  // Verify results (all 3 should fail)
  const success =
    stats.total === 3 && stats.migrated === 0 && stats.skipped === 0 && stats.failed === 3;

  if (success) {
    console.log('✓ Test passed: Missing fields correctly rejected');
    return true;
  } else {
    console.log(`✗ Test failed: Expected 3 failed, got ${stats.failed}`);
    return false;
  }
}

/**
 * Test Case 5: Dry-run mode -> no files modified
 */
function testDryRun(testDir: string): boolean {
  console.log('\n=== Test 5: Dry Run Mode ===');

  // Create test export
  createLegacyExport(testDir, 'testservice', 'chat-005', 'Test Chat 5');

  // Run migration in dry-run mode
  const options: MigrationOptions = {
    service: 'testservice',
    exportsBase: testDir,
    dryRun: true,
    removeLegacy: false,
    verbose: false,
  };

  const stats = migrateLegacyExports(options);

  // Verify stats show migration would succeed
  if (stats.migrated !== 1) {
    console.log(`✗ Test failed: Dry run should report 1 migrated, got ${stats.migrated}`);
    return false;
  }

  // Verify no files were actually created in cur/
  const curDir = path.join(testDir, 'testservice', 'cur');
  if (!fs.existsSync(curDir)) {
    console.log('✓ Test passed: Dry run did not modify files');
    return true;
  }

  const files = fs.readdirSync(curDir);
  const foundFile = files.some(f => f.includes('chat-005'));

  if (!foundFile) {
    console.log('✓ Test passed: Dry run did not modify files');
    return true;
  } else {
    console.log('✗ Test failed: Dry run modified files');
    return false;
  }
}

/**
 * Test Case 6: Remove legacy mode -> legacy files deleted
 */
function testRemoveLegacy(testDir: string): boolean {
  console.log('\n=== Test 6: Remove Legacy Files ===');

  // Create test export
  const filepath = createLegacyExport(testDir, 'testservice', 'chat-006', 'Test Chat 6');

  // Run migration with remove-legacy
  const options: MigrationOptions = {
    service: 'testservice',
    exportsBase: testDir,
    dryRun: false,
    removeLegacy: true,
    verbose: false,
  };

  const stats = migrateLegacyExports(options);

  // Verify stats
  if (stats.migrated !== 1 || stats.removed !== 1) {
    console.log(
      `✗ Test failed: Expected 1 migrated and 1 removed, got ${stats.migrated}/${stats.removed}`,
    );
    return false;
  }

  // Verify legacy file was deleted
  if (fs.existsSync(filepath)) {
    console.log('✗ Test failed: Legacy file still exists');
    return false;
  }

  // Verify file exists in cur/
  const curDir = path.join(testDir, 'testservice', 'cur');
  const files = fs.readdirSync(curDir);
  const foundFile = files.some(f => f.includes('chat-006'));

  if (foundFile) {
    console.log('✓ Test passed: Legacy file removed, Maildir file created');
    return true;
  } else {
    console.log('✗ Test failed: Maildir file not found');
    return false;
  }
}

/**
 * Test Case 7: Data integrity verification
 *
 * Ensures that migrated data is identical to original data
 */
function testDataIntegrity(testDir: string): boolean {
  console.log('\n=== Test 7: Data Integrity ===');

  const chatId = 'chat-007';
  const service = 'testservice';
  const title = 'Test Chat 7';

  // Create test export with specific data
  const filepath = createLegacyExport(testDir, service, chatId, title);
  const originalData = JSON.parse(fs.readFileSync(filepath, 'utf-8'));

  // Run migration
  const options: MigrationOptions = {
    service: service,
    exportsBase: testDir,
    dryRun: false,
    removeLegacy: false,
    verbose: false,
  };

  const stats = migrateLegacyExports(options);

  if (stats.migrated !== 1) {
    console.log(`✗ Test failed: Migration did not succeed`);
    return false;
  }

  // Read migrated file
  const curDir = path.join(testDir, service, 'cur');
  const files = fs.readdirSync(curDir);
  const migratedFile = files.find(f => f.includes(chatId.replace(/[/:]/g, '_')));

  if (!migratedFile) {
    console.log('✗ Test failed: Migrated file not found');
    return false;
  }

  const migratedPath = path.join(curDir, migratedFile);
  const migratedData = JSON.parse(fs.readFileSync(migratedPath, 'utf-8'));

  // Compare key fields
  const metadataMatch =
    originalData.metadata.chatId === migratedData.metadata.chatId &&
    originalData.metadata.title === migratedData.metadata.title &&
    originalData.metadata.url === migratedData.metadata.url &&
    originalData.metadata.service === migratedData.metadata.service;

  const messagesMatch =
    originalData.messages.length === migratedData.messages.length &&
    originalData.messages.every(
      (msg: any, i: number) =>
        msg.role === migratedData.messages[i].role &&
        msg.content === migratedData.messages[i].content,
    );

  if (metadataMatch && messagesMatch) {
    console.log('✓ Test passed: Data integrity verified');
    return true;
  } else {
    console.log('✗ Test failed: Data mismatch after migration');
    return false;
  }
}

// =============================================================================
// Test Runner
// =============================================================================

/**
 * Run all tests
 */
function runTests(): void {
  console.log('='.repeat(60));
  console.log('Legacy Migration Test Suite');
  console.log('='.repeat(60));

  const results: { name: string; passed: boolean }[] = [];

  // Test 1: Valid migration
  const testDir1 = createTestDir();
  results.push({ name: 'Valid Migration', passed: testValidMigration(testDir1) });
  cleanupTestDir(testDir1);

  // Test 2: Duplicate skip
  const testDir2 = createTestDir();
  results.push({ name: 'Duplicate Skip', passed: testDuplicateSkip(testDir2) });
  cleanupTestDir(testDir2);

  // Test 3: Malformed JSON
  const testDir3 = createTestDir();
  results.push({ name: 'Malformed JSON', passed: testMalformedJson(testDir3) });
  cleanupTestDir(testDir3);

  // Test 4: Missing fields
  const testDir4 = createTestDir();
  results.push({ name: 'Missing Fields', passed: testMissingFields(testDir4) });
  cleanupTestDir(testDir4);

  // Test 5: Dry run
  const testDir5 = createTestDir();
  results.push({ name: 'Dry Run Mode', passed: testDryRun(testDir5) });
  cleanupTestDir(testDir5);

  // Test 6: Remove legacy
  const testDir6 = createTestDir();
  results.push({ name: 'Remove Legacy', passed: testRemoveLegacy(testDir6) });
  cleanupTestDir(testDir6);

  // Test 7: Data integrity
  const testDir7 = createTestDir();
  results.push({ name: 'Data Integrity', passed: testDataIntegrity(testDir7) });
  cleanupTestDir(testDir7);

  // Print summary
  console.log('\n' + '='.repeat(60));
  console.log('Test Summary');
  console.log('='.repeat(60));

  const passed = results.filter(r => r.passed).length;
  const failed = results.filter(r => !r.passed).length;

  for (const result of results) {
    const status = result.passed ? '✓ PASS' : '✗ FAIL';
    console.log(`${status}: ${result.name}`);
  }

  console.log('\n' + '-'.repeat(60));
  console.log(`Total: ${results.length} tests`);
  console.log(`Passed: ${passed}`);
  console.log(`Failed: ${failed}`);
  console.log('='.repeat(60));

  if (failed > 0) {
    process.exit(1);
  }
}

// =============================================================================
// Entry Point
// =============================================================================

runTests();
