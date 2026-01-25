#!/usr/bin/env npx ts-node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Test Suite for Message Threading
 *
 * Comprehensive tests for email threading functionality:
 * - Message-ID generation (RFC 5322 compliance)
 * - Threading header creation
 * - EML file format validation
 * - Conversation tree building
 * - Tree visualization
 * - Edit detection
 * - Backward compatibility
 *
 * Test execution:
 * ```bash
 * npx ts-node scripts/test-message-threading.ts
 * ```
 */

import * as fs from 'fs';
import * as path from 'path';
import * as os from 'os';
import {
  generateMessageId,
  parseMessageId,
  generateThreadingMetadata,
  formatRFC2822Date,
  encodeEmailHeader,
  escapeEmailBody,
  generateEMLContent,
  buildConversationTree,
  generateTreeVisualization,
  assignThreadingMetadata,
} from './threading-exporter.js';
import type { ChatMessage, ChatExport } from './chat-export-interfaces.js';
import { ChatMaildir } from './chat-maildir.js';

// =============================================================================
// Test Utilities
// =============================================================================

let testsPassed = 0;
let testsFailed = 0;
const failedTests: string[] = [];

/**
 * Assert helper for tests
 */
function assert(condition: boolean, message: string): void {
  if (!condition) {
    console.error(`  ❌ FAIL: ${message}`);
    testsFailed++;
    failedTests.push(message);
  } else {
    console.log(`  ✅ PASS: ${message}`);
    testsPassed++;
  }
}

/**
 * Assert equality helper
 */
function assertEqual<T>(actual: T, expected: T, message: string): void {
  if (actual !== expected) {
    console.error(`  ❌ FAIL: ${message}`);
    console.error(`    Expected: ${JSON.stringify(expected)}`);
    console.error(`    Actual:   ${JSON.stringify(actual)}`);
    testsFailed++;
    failedTests.push(message);
  } else {
    console.log(`  ✅ PASS: ${message}`);
    testsPassed++;
  }
}

/**
 * Assert array equality helper
 */
function assertArrayEqual<T>(actual: T[], expected: T[], message: string): void {
  const actualJson = JSON.stringify(actual);
  const expectedJson = JSON.stringify(expected);

  if (actualJson !== expectedJson) {
    console.error(`  ❌ FAIL: ${message}`);
    console.error(`    Expected: ${expectedJson}`);
    console.error(`    Actual:   ${actualJson}`);
    testsFailed++;
    failedTests.push(message);
  } else {
    console.log(`  ✅ PASS: ${message}`);
    testsPassed++;
  }
}

/**
 * Test section header
 */
function testSection(title: string): void {
  console.log(`\n${'='.repeat(80)}`);
  console.log(`📋 ${title}`);
  console.log('='.repeat(80));
}

// =============================================================================
// Test Cases
// =============================================================================

/**
 * Test Message-ID Generation (RFC 5322)
 */
function testMessageIdGeneration(): void {
  testSection('Message-ID Generation (RFC 5322)');

  // Test basic generation
  const messageId1 = generateMessageId('ChatGPT', 'abc123', 0, 1737820000);
  assert(messageId1 === '<1737820000.000.abc123@chatgpt.chat>', 'Message-ID format is correct');

  // Test service name sanitization
  const messageId2 = generateMessageId('Chat GPT-2.0', 'xyz', 5, 1737820000);
  assert(
    messageId2 === '<1737820000.005.xyz@chatgpt20.chat>',
    'Service name is sanitized (alphanumeric only)',
  );

  // Test chat ID sanitization
  const messageId3 = generateMessageId('Claude', 'chat/id:123', 10, 1737820000);
  assert(
    messageId3 === '<1737820000.010.chatid123@claude.chat>',
    'Chat ID is sanitized (removes special chars)',
  );

  // Test index zero-padding
  const messageId4 = generateMessageId('Gemini', 'test', 99, 1737820000);
  assert(messageId4.includes('.099.'), 'Index is zero-padded to 3 digits');

  // Test uniqueness (different timestamps)
  const messageId5 = generateMessageId('Grok', 'test', 0, 1737820000);
  const messageId6 = generateMessageId('Grok', 'test', 0, 1737820001);
  assert(messageId5 !== messageId6, 'Different timestamps produce different IDs');

  // Test uniqueness (different indices)
  const messageId7 = generateMessageId('Grok', 'test', 0, 1737820000);
  const messageId8 = generateMessageId('Grok', 'test', 1, 1737820000);
  assert(messageId7 !== messageId8, 'Different indices produce different IDs');
}

/**
 * Test Message-ID Parsing
 */
function testMessageIdParsing(): void {
  testSection('Message-ID Parsing');

  const messageId = '<1737820000.042.abc123@chatgpt.chat>';
  const parsed = parseMessageId(messageId);

  assert(parsed !== null, 'Message-ID parses successfully');
  assertEqual(parsed?.timestamp, 1737820000, 'Timestamp parsed correctly');
  assertEqual(parsed?.index, 42, 'Index parsed correctly');
  assertEqual(parsed?.chatId, 'abc123', 'Chat ID parsed correctly');
  assertEqual(parsed?.service, 'chatgpt', 'Service parsed correctly');

  // Test invalid format
  const invalid = parseMessageId('invalid-format');
  assert(invalid === null, 'Invalid Message-ID returns null');
}

/**
 * Test Threading Metadata Generation
 */
function testThreadingMetadata(): void {
  testSection('Threading Metadata Generation');

  // Test root message (no parent)
  const rootMetadata = generateThreadingMetadata('ChatGPT', 'chat1', 0);
  assert(rootMetadata.messageId !== undefined, 'Root message has Message-ID');
  assert(rootMetadata.inReplyTo === undefined, 'Root message has no In-Reply-To');
  assert(rootMetadata.references === undefined, 'Root message has no References');
  assertEqual(rootMetadata.version, 1, 'Root message has version 1');

  // Test reply message
  const parentId = '<1737820000.000.chat1@chatgpt.chat>';
  const replyMetadata = generateThreadingMetadata('ChatGPT', 'chat1', 1, parentId, [parentId]);
  assert(replyMetadata.messageId !== undefined, 'Reply message has Message-ID');
  assertEqual(replyMetadata.inReplyTo, parentId, 'Reply has In-Reply-To');
  assertArrayEqual(replyMetadata.references || [], [parentId], 'Reply has References');

  // Test edit message
  const originalId = '<1737820000.000.chat1@chatgpt.chat>';
  const editMetadata = generateThreadingMetadata(
    'ChatGPT',
    'chat1',
    2,
    originalId,
    [originalId],
    originalId,
    2,
  );
  assert(editMetadata.editOf === originalId, 'Edit has editOf field');
  assertEqual(editMetadata.version, 2, 'Edit has version 2');
}

/**
 * Test RFC 2822 Date Formatting
 */
function testRFC2822Date(): void {
  testSection('RFC 2822 Date Formatting');

  // Test specific date
  const date = new Date('2026-01-25T12:00:00Z');
  const formatted = formatRFC2822Date(date);

  assert(formatted.includes('25 Jan 2026'), 'Date formatted correctly');
  assert(formatted.includes('12:00:00'), 'Time formatted correctly');
  assert(formatted.includes('+0000'), 'Timezone included');
  assert(/^[A-Z][a-z]{2},/.test(formatted), 'Starts with day name');
}

/**
 * Test Email Header Encoding
 */
function testEmailHeaderEncoding(): void {
  testSection('Email Header Encoding');

  // Test ASCII text (no encoding needed)
  const ascii = encodeEmailHeader('Simple ASCII Text');
  assertEqual(ascii, 'Simple ASCII Text', 'ASCII text not encoded');

  // Test non-ASCII text (should be encoded)
  const nonAscii = encodeEmailHeader('Hello 世界');
  assert(nonAscii.includes('=?UTF-8?B?'), 'Non-ASCII text is base64 encoded');
  assert(nonAscii.includes('?='), 'Encoding wrapper is correct');
}

/**
 * Test Email Body Escaping
 */
function testEmailBodyEscaping(): void {
  testSection('Email Body Escaping');

  // Test line ending normalization
  const text1 = 'Line 1\nLine 2\rLine 3\r\nLine 4';
  const escaped1 = escapeEmailBody(text1);
  assert(!escaped1.includes('\n\n'), 'Line endings normalized to CRLF');
  assert(escaped1.includes('\r\n'), 'CRLF present');

  // Test "From " escaping (mbox format)
  const text2 = 'From the beginning\nFrom space issue';
  const escaped2 = escapeEmailBody(text2);
  assert(escaped2.includes('>From the beginning'), '"From " at line start is escaped');
}

/**
 * Test EML File Generation
 */
function testEMLGeneration(): void {
  testSection('EML File Generation');

  const message: ChatMessage = {
    role: 'user',
    content: 'Hello, how are you?',
    timestamp: '2026-01-25T12:00:00Z',
    threading: {
      messageId: '<1737820000.000.chat1@chatgpt.chat>',
      version: 1,
    },
  };

  const eml = generateEMLContent(message, 'ChatGPT', 'Test Chat');

  // Verify headers present
  assert(eml.includes('Message-ID: <1737820000.000.chat1@chatgpt.chat>'), 'Message-ID present');
  assert(eml.includes('From: user@example.com'), 'From header present');
  assert(eml.includes('To: assistant@chatgpt.chat'), 'To header present');
  assert(eml.includes('Date: '), 'Date header present');
  assert(eml.includes('Subject: '), 'Subject header present');
  assert(eml.includes('Content-Type: text/plain; charset=utf-8'), 'Content-Type present');
  assert(eml.includes('X-Message-Role: user'), 'Custom role header present');
  assert(eml.includes('X-Chat-Service: ChatGPT'), 'Custom service header present');

  // Verify body separator
  assert(eml.includes('\r\n\r\n'), 'Header-body separator present');

  // Verify content
  assert(eml.includes('Hello, how are you?'), 'Message content present');

  // Test reply message (with In-Reply-To)
  const replyMessage: ChatMessage = {
    role: 'assistant',
    content: 'I am doing well, thank you!',
    threading: {
      messageId: '<1737820000.001.chat1@chatgpt.chat>',
      inReplyTo: '<1737820000.000.chat1@chatgpt.chat>',
      references: ['<1737820000.000.chat1@chatgpt.chat>'],
      version: 1,
    },
  };

  const replyEml = generateEMLContent(replyMessage, 'ChatGPT', 'Test Chat');
  assert(
    replyEml.includes('In-Reply-To: <1737820000.000.chat1@chatgpt.chat>'),
    'In-Reply-To header present',
  );
  assert(
    replyEml.includes('References: <1737820000.000.chat1@chatgpt.chat>'),
    'References present',
  );

  // Test edit message (with X-Edit-Of)
  const editMessage: ChatMessage = {
    role: 'user',
    content: 'Hello, how are you doing?',
    threading: {
      messageId: '<1737820000.002.chat1@chatgpt.chat>',
      inReplyTo: '<1737820000.000.chat1@chatgpt.chat>',
      editOf: '<1737820000.000.chat1@chatgpt.chat>',
      version: 2,
    },
  };

  const editEml = generateEMLContent(editMessage, 'ChatGPT', 'Test Chat');
  assert(
    editEml.includes('X-Edit-Of: <1737820000.000.chat1@chatgpt.chat>'),
    'X-Edit-Of header present',
  );
  assert(editEml.includes('X-Version: 2'), 'X-Version header present');
}

/**
 * Test Conversation Tree Building
 */
function testConversationTree(): void {
  testSection('Conversation Tree Building');

  // Create sample conversation with threading
  const messages: ChatMessage[] = [
    {
      role: 'user',
      content: 'Original question',
      threading: {
        messageId: '<msg-001@test.chat>',
        version: 1,
      },
    },
    {
      role: 'assistant',
      content: 'Response to original',
      threading: {
        messageId: '<msg-002@test.chat>',
        inReplyTo: '<msg-001@test.chat>',
        references: ['<msg-001@test.chat>'],
        version: 1,
      },
    },
    {
      role: 'user',
      content: 'Edited question',
      threading: {
        messageId: '<msg-003@test.chat>',
        inReplyTo: '<msg-001@test.chat>',
        editOf: '<msg-001@test.chat>',
        version: 2,
      },
    },
    {
      role: 'assistant',
      content: 'Response to edit',
      threading: {
        messageId: '<msg-004@test.chat>',
        inReplyTo: '<msg-003@test.chat>',
        references: ['<msg-001@test.chat>', '<msg-003@test.chat>'],
        version: 1,
      },
    },
  ];

  const chatExport: ChatExport = {
    metadata: {
      chatId: 'test-chat',
      service: 'TestService',
      url: 'https://test.com/chat',
      title: 'Test Chat',
      discoveredAt: new Date().toISOString(),
    },
    messages,
  };

  const tree = buildConversationTree(chatExport);

  assertEqual(tree.chatId, 'test-chat', 'Tree has correct chat ID');
  assertEqual(tree.service, 'TestService', 'Tree has correct service');
  assertEqual(tree.rootMessages.length, 1, 'Tree has one root message');
  assertEqual(tree.rootMessages[0], '<msg-001@test.chat>', 'Root message is msg-001');

  // Verify thread nodes
  const node1 = tree.threads.get('<msg-001@test.chat>');
  assert(node1 !== undefined, 'Node 1 exists');
  assertEqual(node1?.children.length, 2, 'Node 1 has 2 children');
  assert(!!node1?.children.includes('<msg-002@test.chat>'), 'Node 1 child: msg-002');
  assert(!!node1?.children.includes('<msg-003@test.chat>'), 'Node 1 child: msg-003');

  const node3 = tree.threads.get('<msg-003@test.chat>');
  assert(node3 !== undefined, 'Node 3 exists');
  assertEqual(node3?.isEdit, true, 'Node 3 is an edit');
  assertEqual(node3?.editOf, '<msg-001@test.chat>', 'Node 3 edits msg-001');
  assertEqual(node3?.version, 2, 'Node 3 is version 2');
}

/**
 * Test Tree Visualization
 */
function testTreeVisualization(): void {
  testSection('Tree Visualization');

  const messages: ChatMessage[] = [
    {
      role: 'user',
      content: 'Original question',
      threading: {
        messageId: '<msg-001@test.chat>',
        version: 1,
      },
    },
    {
      role: 'assistant',
      content: 'Response',
      threading: {
        messageId: '<msg-002@test.chat>',
        inReplyTo: '<msg-001@test.chat>',
        references: ['<msg-001@test.chat>'],
        version: 1,
      },
    },
  ];

  const chatExport: ChatExport = {
    metadata: {
      chatId: 'test',
      service: 'Test',
      url: 'https://test.com',
      title: 'Test',
      discoveredAt: new Date().toISOString(),
    },
    messages,
  };

  const tree = buildConversationTree(chatExport);
  const visualization = generateTreeVisualization(chatExport, tree);

  assert(visualization.includes('Chat: test (Test)'), 'Visualization has header');
  assert(visualization.includes('<msg-001@test.chat>'), 'Shows message IDs');
  assert(visualization.includes('Original question'), 'Shows message content');
  assert(visualization.includes('(user)'), 'Shows message role');
  assert(visualization.includes('└─') || visualization.includes('├─'), 'Has tree structure');
}

/**
 * Test Threading Metadata Assignment
 */
function testThreadingAssignment(): void {
  testSection('Threading Metadata Assignment');

  const messages: ChatMessage[] = [
    { role: 'user', content: 'Message 1' },
    { role: 'assistant', content: 'Message 2' },
    { role: 'user', content: 'Message 3' },
  ];

  const threaded = assignThreadingMetadata(messages, 'TestService', 'chat123');

  assertEqual(threaded.length, 3, 'All messages have threading');

  // Check first message (root)
  assert(threaded[0].threading !== undefined, 'Message 0 has threading');
  assert(threaded[0].threading?.messageId !== undefined, 'Message 0 has Message-ID');
  assert(threaded[0].threading?.inReplyTo === undefined, 'Message 0 has no parent');

  // Check second message (reply)
  assert(threaded[1].threading !== undefined, 'Message 1 has threading');
  assertEqual(
    threaded[1].threading?.inReplyTo,
    threaded[0].threading?.messageId,
    'Message 1 replies to 0',
  );
  assert(threaded[1].threading?.references !== undefined, 'Message 1 has references');

  // Check third message (reply to chain)
  assert(threaded[2].threading !== undefined, 'Message 2 has threading');
  assert(threaded[2].threading?.references !== undefined, 'Message 2 has references');
  assert(threaded[2].threading!.references!.length === 2, 'Message 2 references chain length is 2');
}

/**
 * Test Maildir Threading Export
 */
function testMaildirThreadingExport(): void {
  testSection('Maildir Threading Export');

  // Create temporary directory for test
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'threading-test-'));

  try {
    const maildir = new ChatMaildir(tmpDir, 'TestService');

    const chatExport: ChatExport = {
      metadata: {
        chatId: 'test-chat',
        service: 'TestService',
        url: 'https://test.com',
        title: 'Test Chat',
        discoveredAt: new Date().toISOString(),
      },
      messages: [
        { role: 'user', content: 'Hello' },
        { role: 'assistant', content: 'Hi there!' },
      ],
    };

    // Export with threading
    const chatDir = maildir.exportChatWithThreading(chatExport);

    // Verify directory structure
    assert(fs.existsSync(chatDir), 'Chat directory created');
    assert(fs.existsSync(path.join(chatDir, 'messages')), 'Messages directory created');
    assert(fs.existsSync(path.join(chatDir, 'index.json')), 'Index file created');
    assert(fs.existsSync(path.join(chatDir, 'tree.txt')), 'Tree file created');

    // Verify EML files
    const messagesDir = path.join(chatDir, 'messages');
    const emlFiles = fs.readdirSync(messagesDir).filter(f => f.endsWith('.eml'));
    assertEqual(emlFiles.length, 2, 'Two EML files created');

    // Verify index.json
    const indexData = maildir.readThreadingExport('test-chat');
    assert(indexData !== null, 'Index data readable');
    assertEqual(indexData?.chatId, 'test-chat', 'Index has correct chat ID');
    assertEqual(indexData?.messageCount, 2, 'Index has correct message count');

    // Verify tree.txt
    const treeText = fs.readFileSync(path.join(chatDir, 'tree.txt'), 'utf-8');
    assert(treeText.includes('Chat: test-chat'), 'Tree has header');
    assert(treeText.includes('Hello'), 'Tree has message content');

    // Test hasThreadingExport
    assert(maildir.hasThreadingExport('test-chat'), 'hasThreadingExport returns true');
    assert(
      !maildir.hasThreadingExport('nonexistent'),
      'hasThreadingExport returns false for missing',
    );
  } finally {
    // Cleanup
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

/**
 * Test Backward Compatibility
 */
function testBackwardCompatibility(): void {
  testSection('Backward Compatibility');

  // Create temporary directory for test
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'compat-test-'));

  try {
    const maildir = new ChatMaildir(tmpDir, 'TestService');

    // Export chat using traditional method (JSON file)
    const chatExport: ChatExport = {
      metadata: {
        chatId: 'legacy-chat',
        service: 'TestService',
        url: 'https://test.com',
        title: 'Legacy Chat',
        discoveredAt: new Date().toISOString(),
      },
      messages: [
        { role: 'user', content: 'Hello' },
        { role: 'assistant', content: 'Hi!' },
      ],
    };

    // Add to new/ and claim for download
    maildir.addDiscoveredChat(chatExport.metadata);
    const claimed = maildir.claimChatForDownload();
    assert(claimed !== null, 'Chat claimed successfully');

    // Complete download (traditional method)
    maildir.completeChatDownload(claimed!.filename, chatExport);

    // Verify traditional export
    const existingChat = maildir.readExistingChat('legacy-chat');
    assert(existingChat !== null, 'Legacy chat readable');
    assertEqual(existingChat?.messages.length, 2, 'Legacy chat has messages');

    // Verify threading export can coexist
    maildir.exportChatWithThreading(chatExport);
    assert(maildir.hasThreadingExport('legacy-chat'), 'Threading export created alongside legacy');
  } finally {
    // Cleanup
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

// =============================================================================
// Test Runner
// =============================================================================

/**
 * Run all tests
 */
function runAllTests(): void {
  console.log('\n' + '='.repeat(80));
  console.log('🧪 Message Threading Test Suite');
  console.log('='.repeat(80));

  try {
    testMessageIdGeneration();
    testMessageIdParsing();
    testThreadingMetadata();
    testRFC2822Date();
    testEmailHeaderEncoding();
    testEmailBodyEscaping();
    testEMLGeneration();
    testConversationTree();
    testTreeVisualization();
    testThreadingAssignment();
    testMaildirThreadingExport();
    testBackwardCompatibility();
  } catch (error) {
    console.error('\n❌ Test execution error:', error);
    testsFailed++;
  }

  // Print summary
  console.log('\n' + '='.repeat(80));
  console.log('📊 Test Summary');
  console.log('='.repeat(80));
  console.log(`✅ Passed: ${testsPassed}`);
  console.log(`❌ Failed: ${testsFailed}`);

  if (testsFailed > 0) {
    console.log('\n❌ Failed tests:');
    for (const test of failedTests) {
      console.log(`  - ${test}`);
    }
    process.exit(1);
  } else {
    console.log('\n🎉 All tests passed!');
    process.exit(0);
  }
}

// =============================================================================
// Main
// =============================================================================

// Run tests when script is executed directly
runAllTests();
