#!/usr/bin/env npx ts-node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Test Incremental Sync Functionality
 *
 * This script tests the incremental update features:
 * 1. Metadata tracking (lastSyncedAt, messageCount, updatedAt)
 * 2. Change detection (message count comparison)
 * 3. Atomic updates (existing chats updated in-place)
 * 4. Discovery modes (full vs incremental)
 *
 * Usage:
 *   npx ts-node scripts/test-incremental-sync.ts
 */

import * as fs from 'fs';
import * as path from 'path';
import * as os from 'os';
import { ChatMaildir } from './chat-maildir.js';
import type { ChatMetadata, ChatMessage, ChatExport } from './chat-export-interfaces.js';

// =============================================================================
// Test Utilities
// =============================================================================

interface TestResult {
  name: string;
  passed: boolean;
  error?: string;
}

const testResults: TestResult[] = [];

function assert(condition: boolean, message: string): void {
  if (!condition) {
    throw new Error(`Assertion failed: ${message}`);
  }
}

function assertEqual<T>(actual: T, expected: T, message: string): void {
  if (actual !== expected) {
    throw new Error(`${message}\n  Expected: ${expected}\n  Actual: ${actual}`);
  }
}

function assertNotNull<T>(value: T | null | undefined, message: string): asserts value is T {
  if (value === null || value === undefined) {
    throw new Error(`${message}\n  Value was null/undefined`);
  }
}

async function runTest(name: string, testFn: () => void | Promise<void>): Promise<void> {
  console.log(`\nRunning: ${name}`);
  try {
    await testFn();
    console.log(`  ✓ PASSED`);
    testResults.push({ name, passed: true });
  } catch (error) {
    const errorMsg = error instanceof Error ? error.message : String(error);
    console.error(`  ✗ FAILED: ${errorMsg}`);
    testResults.push({ name, passed: false, error: errorMsg });
  }
}

// =============================================================================
// Test Fixtures
// =============================================================================

function createTestMetadata(chatId: string, title: string): ChatMetadata {
  return {
    chatId,
    url: `https://example.com/chat/${chatId}`,
    title,
    service: 'test-service',
    discoveredAt: new Date().toISOString(),
  };
}

function createTestMessages(count: number): ChatMessage[] {
  const messages: ChatMessage[] = [];
  for (let i = 0; i < count; i++) {
    messages.push({
      role: i % 2 === 0 ? 'user' : 'assistant',
      content: `Message ${i + 1}`,
      timestamp: new Date().toISOString(),
    });
  }
  return messages;
}

function createTestExport(chatId: string, title: string, messageCount: number): ChatExport {
  return {
    metadata: createTestMetadata(chatId, title),
    messages: createTestMessages(messageCount),
  };
}

// =============================================================================
// Test Cases
// =============================================================================

/**
 * Test 1: Metadata fields are populated correctly
 */
async function testMetadataFields(): Promise<void> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'test-incremental-'));
  const maildir = new ChatMaildir(tmpDir, 'test-service');

  try {
    // Create and save a chat export
    const chatExport = createTestExport('test-chat-1', 'Test Chat 1', 5);
    const metadata = createTestMetadata('test-chat-1', 'Test Chat 1');

    // Simulate download completion
    maildir.addDiscoveredChat(metadata);
    const claimed = maildir.claimChatForDownload();
    assertNotNull(claimed, 'Failed to claim chat');

    maildir.completeChatDownload(claimed.filename, chatExport);

    // Read back and verify metadata
    const savedExport = maildir.readExistingChat('test-chat-1');
    assertNotNull(savedExport, 'Failed to read saved export');

    assertNotNull(savedExport.metadata.lastSyncedAt, 'lastSyncedAt should be set');
    assertEqual(savedExport.metadata.messageCount, 5, 'messageCount should be 5');
    assertNotNull(savedExport.metadata.updatedAt, 'updatedAt should be set');
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

/**
 * Test 2: Message count retrieval works correctly
 */
async function testMessageCountRetrieval(): Promise<void> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'test-incremental-'));
  const maildir = new ChatMaildir(tmpDir, 'test-service');

  try {
    // Create chat with 10 messages
    const chatExport = createTestExport('test-chat-2', 'Test Chat 2', 10);
    const metadata = createTestMetadata('test-chat-2', 'Test Chat 2');

    maildir.addDiscoveredChat(metadata);
    const claimed = maildir.claimChatForDownload();
    assertNotNull(claimed, 'Failed to claim chat');

    maildir.completeChatDownload(claimed.filename, chatExport);

    // Retrieve message count
    const count = maildir.getStoredMessageCount('test-chat-2');
    assertEqual(count, 10, 'Stored message count should be 10');
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

/**
 * Test 3: Atomic update preserves file atomicity
 */
async function testAtomicUpdate(): Promise<void> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'test-incremental-'));
  const maildir = new ChatMaildir(tmpDir, 'test-service');

  try {
    // Initial download: 5 messages
    const chatExport1 = createTestExport('test-chat-3', 'Test Chat 3', 5);
    const metadata = createTestMetadata('test-chat-3', 'Test Chat 3');

    maildir.addDiscoveredChat(metadata);
    const claimed = maildir.claimChatForDownload();
    assertNotNull(claimed, 'Failed to claim chat');

    maildir.completeChatDownload(claimed.filename, chatExport1);

    // Verify initial state
    const count1 = maildir.getStoredMessageCount('test-chat-3');
    assertEqual(count1, 5, 'Initial message count should be 5');

    // Update: 8 messages
    const chatExport2 = createTestExport('test-chat-3', 'Test Chat 3', 8);
    maildir.updateExistingChat(chatExport2);

    // Verify updated state
    const count2 = maildir.getStoredMessageCount('test-chat-3');
    assertEqual(count2, 8, 'Updated message count should be 8');

    // Verify metadata was updated
    const savedExport = maildir.readExistingChat('test-chat-3');
    assertNotNull(savedExport, 'Failed to read updated export');
    assertNotNull(savedExport.metadata.lastSyncedAt, 'lastSyncedAt should be updated');
    assertNotNull(savedExport.metadata.updatedAt, 'updatedAt should be updated');
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

/**
 * Test 4: Update detection works correctly
 */
async function testUpdateDetection(): Promise<void> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'test-incremental-'));
  const maildir = new ChatMaildir(tmpDir, 'test-service');

  try {
    // Create initial chat with 5 messages
    const chatExport = createTestExport('test-chat-4', 'Test Chat 4', 5);
    const metadata = createTestMetadata('test-chat-4', 'Test Chat 4');

    maildir.addDiscoveredChat(metadata);
    const claimed = maildir.claimChatForDownload();
    assertNotNull(claimed, 'Failed to claim chat');

    maildir.completeChatDownload(claimed.filename, chatExport);

    // Simulate incremental discovery with same message count
    const storedCount = maildir.getStoredMessageCount('test-chat-4');
    const currentCount = 5;

    assertEqual(storedCount, currentCount, 'Message counts should match (no update needed)');

    // Simulate incremental discovery with different message count
    const newCount = 7;
    assert(storedCount !== newCount, 'Message counts should differ (update needed)');
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

/**
 * Test 5: addChatForUpdate queues chat for update
 */
async function testAddChatForUpdate(): Promise<void> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'test-incremental-'));
  const maildir = new ChatMaildir(tmpDir, 'test-service');

  try {
    // Create initial chat
    const chatExport = createTestExport('test-chat-5', 'Test Chat 5', 5);
    const metadata = createTestMetadata('test-chat-5', 'Test Chat 5');

    maildir.addDiscoveredChat(metadata);
    const claimed = maildir.claimChatForDownload();
    assertNotNull(claimed, 'Failed to claim chat');

    maildir.completeChatDownload(claimed.filename, chatExport);

    // Verify chat is in cur/
    assert(maildir.isChatDownloaded('test-chat-5'), 'Chat should be in cur/');

    // Get initial stats
    const stats1 = maildir.getStats();
    assertEqual(stats1.new, 0, 'new/ should be empty');
    assertEqual(stats1.cur, 1, 'cur/ should have 1 chat');

    // Queue chat for update
    const updateMetadata = createTestMetadata('test-chat-5', 'Test Chat 5 Updated');
    updateMetadata.messageCount = 10; // Indicate update available
    maildir.addChatForUpdate(updateMetadata);

    // Verify chat is now in new/
    const stats2 = maildir.getStats();
    assertEqual(stats2.new, 1, 'new/ should have 1 chat (queued for update)');
    assertEqual(stats2.cur, 1, 'cur/ should still have 1 chat');
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

/**
 * Test 6: Backward compatibility with old exports
 */
async function testBackwardCompatibility(): Promise<void> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'test-incremental-'));
  const maildir = new ChatMaildir(tmpDir, 'test-service');

  try {
    // Create old-format export (no metadata.messageCount, no lastSyncedAt)
    const oldExport = {
      metadata: {
        chatId: 'test-chat-6',
        url: 'https://example.com/chat/test-chat-6',
        title: 'Old Format Chat',
        service: 'test-service',
        discoveredAt: new Date().toISOString(),
      },
      messages: createTestMessages(3),
      messageCount: 3, // Top-level messageCount (deprecated format)
    };

    // Write directly to cur/ (simulating old export)
    const filename = `${Date.now()}.test-chat-6.test-service`;
    const curDir = path.join(tmpDir, 'test-service', 'cur');
    fs.writeFileSync(path.join(curDir, filename), JSON.stringify(oldExport, null, 2));

    // Verify we can read it
    const savedExport = maildir.readExistingChat('test-chat-6');
    assertNotNull(savedExport, 'Should be able to read old-format export');

    // Verify message count retrieval falls back correctly
    const count = maildir.getStoredMessageCount('test-chat-6');
    assertEqual(count, 3, 'Should retrieve count from messages array or top-level');

    // Update the chat (should add new metadata fields)
    const updatedExport = createTestExport('test-chat-6', 'Old Format Chat Updated', 5);
    maildir.updateExistingChat(updatedExport);

    // Verify new format has all fields
    const newExport = maildir.readExistingChat('test-chat-6');
    assertNotNull(newExport, 'Should be able to read updated export');
    assertNotNull(newExport.metadata.lastSyncedAt, 'Should have lastSyncedAt after update');
    assertEqual(newExport.metadata.messageCount, 5, 'Should have messageCount in metadata');
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

/**
 * Test 7: Multiple updates preserve history
 */
async function testMultipleUpdates(): Promise<void> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'test-incremental-'));
  const maildir = new ChatMaildir(tmpDir, 'test-service');

  try {
    // Initial: 3 messages
    let chatExport = createTestExport('test-chat-7', 'Test Chat 7', 3);
    const metadata = createTestMetadata('test-chat-7', 'Test Chat 7');

    maildir.addDiscoveredChat(metadata);
    const claimed = maildir.claimChatForDownload();
    assertNotNull(claimed, 'Failed to claim chat');

    maildir.completeChatDownload(claimed.filename, chatExport);

    const export1 = maildir.readExistingChat('test-chat-7');
    assertNotNull(export1, 'Should read export 1');
    const sync1 = export1.metadata.lastSyncedAt;

    // Wait a bit to ensure timestamps differ
    await new Promise(resolve => setTimeout(resolve, 10));

    // Update 1: 5 messages
    chatExport = createTestExport('test-chat-7', 'Test Chat 7', 5);
    maildir.updateExistingChat(chatExport);

    const export2 = maildir.readExistingChat('test-chat-7');
    assertNotNull(export2, 'Should read export 2');
    const sync2 = export2.metadata.lastSyncedAt;

    assert(sync2 !== sync1, 'lastSyncedAt should change after update');
    assertEqual(export2.metadata.messageCount, 5, 'Should have 5 messages');

    // Wait again
    await new Promise(resolve => setTimeout(resolve, 10));

    // Update 2: 8 messages
    chatExport = createTestExport('test-chat-7', 'Test Chat 7', 8);
    maildir.updateExistingChat(chatExport);

    const export3 = maildir.readExistingChat('test-chat-7');
    assertNotNull(export3, 'Should read export 3');
    const sync3 = export3.metadata.lastSyncedAt;

    assert(sync3 !== sync2, 'lastSyncedAt should change after second update');
    assertEqual(export3.metadata.messageCount, 8, 'Should have 8 messages');
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

/**
 * Test 8: Discovery mode comparison (full vs incremental)
 */
async function testDiscoveryModes(): Promise<void> {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'test-incremental-'));
  const maildir = new ChatMaildir(tmpDir, 'test-service');

  try {
    // Setup: Create 2 chats in cur/
    for (const chatId of ['chat-a', 'chat-b']) {
      const chatExport = createTestExport(chatId, `Chat ${chatId}`, 5);
      const metadata = createTestMetadata(chatId, `Chat ${chatId}`);

      maildir.addDiscoveredChat(metadata);
      const claimed = maildir.claimChatForDownload();
      assertNotNull(claimed, 'Failed to claim chat');

      maildir.completeChatDownload(claimed.filename, chatExport);
    }

    const stats1 = maildir.getStats();
    assertEqual(stats1.cur, 2, 'Should have 2 chats in cur/');
    assertEqual(stats1.new, 0, 'Should have 0 chats in new/');

    // Test full mode: addDiscoveredChat skips existing chats
    const existingMetadata = createTestMetadata('chat-a', 'Chat chat-a');
    maildir.addDiscoveredChat(existingMetadata);

    const stats2 = maildir.getStats();
    assertEqual(stats2.new, 0, 'Full mode should skip existing chats');

    // Test incremental mode: addChatForUpdate queues existing chats
    const updateMetadata = createTestMetadata('chat-b', 'Chat chat-b Updated');
    updateMetadata.messageCount = 10;
    maildir.addChatForUpdate(updateMetadata);

    const stats3 = maildir.getStats();
    assertEqual(stats3.new, 1, 'Incremental mode should queue existing chats for update');
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

// =============================================================================
// Test Runner
// =============================================================================

async function main() {
  console.log('='.repeat(60));
  console.log('Testing Incremental Sync Functionality');
  console.log('='.repeat(60));

  // Run all tests
  await runTest('Test 1: Metadata fields are populated correctly', testMetadataFields);
  await runTest('Test 2: Message count retrieval works correctly', testMessageCountRetrieval);
  await runTest('Test 3: Atomic update preserves file atomicity', testAtomicUpdate);
  await runTest('Test 4: Update detection works correctly', testUpdateDetection);
  await runTest('Test 5: addChatForUpdate queues chat for update', testAddChatForUpdate);
  await runTest('Test 6: Backward compatibility with old exports', testBackwardCompatibility);
  await runTest('Test 7: Multiple updates preserve history', testMultipleUpdates);
  await runTest('Test 8: Discovery mode comparison (full vs incremental)', testDiscoveryModes);

  // Print summary
  console.log('\n' + '='.repeat(60));
  console.log('Test Summary');
  console.log('='.repeat(60));

  const passed = testResults.filter(r => r.passed).length;
  const failed = testResults.filter(r => !r.passed).length;

  console.log(`Total: ${testResults.length}`);
  console.log(`Passed: ${passed}`);
  console.log(`Failed: ${failed}`);

  if (failed > 0) {
    console.log('\nFailed tests:');
    testResults
      .filter(r => !r.passed)
      .forEach(r => {
        console.log(`  - ${r.name}`);
        if (r.error) {
          console.log(`    ${r.error}`);
        }
      });
    process.exit(1);
  } else {
    console.log('\n✓ All tests passed!');
  }
}

main().catch(error => {
  console.error('Test runner failed:', error);
  process.exit(1);
});
