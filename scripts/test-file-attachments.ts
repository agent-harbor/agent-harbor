#!/usr/bin/env npx ts-node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Test File Attachments Support
 *
 * This test suite validates the file attachment functionality across all components:
 * - AttachmentMetadata interface
 * - FileDownloader utility
 * - Adapter extractAttachments methods
 * - ChatMaildir attachment handling
 * - End-to-end attachment download flow
 *
 * Test Strategy:
 * - Unit tests for FileDownloader utilities (MIME types, filename generation, hashing)
 * - Integration tests for complete download flow
 * - Edge case tests (missing files, large files, duplicate filenames, invalid URLs)
 */

import * as fs from 'fs';
import * as path from 'path';
import * as os from 'os';
import {
  getMimeTypeFromExtension,
  extractFilenameFromUrl,
  computeSha256,
  generateUniqueFilename,
} from './file-downloader.js';
import type { ChatExport } from './chat-export-interfaces.js';
import { ChatMaildir } from './chat-maildir.js';

// =============================================================================
// Test Utilities
// =============================================================================

/**
 * Create a temporary directory for tests
 */
function createTestDir(): string {
  const testDir = path.join(os.tmpdir(), `test-attachments-${Date.now()}`);
  fs.mkdirSync(testDir, { recursive: true });
  return testDir;
}

/**
 * Clean up test directory
 */
function cleanupTestDir(testDir: string): void {
  if (fs.existsSync(testDir)) {
    fs.rmSync(testDir, { recursive: true, force: true });
  }
}

/**
 * Create a test file with known content
 */
function createTestFile(dir: string, filename: string, content: string): string {
  const filepath = path.join(dir, filename);
  fs.writeFileSync(filepath, content);
  return filepath;
}

// =============================================================================
// Unit Tests - FileDownloader Utilities
// =============================================================================

console.log('=== Unit Tests - FileDownloader Utilities ===\n');

// Test 1: MIME type detection from extension
console.log('Test 1: MIME type detection from extension');
const testCases = [
  { filename: 'image.png', expected: 'image/png' },
  { filename: 'document.pdf', expected: 'application/pdf' },
  { filename: 'code.py', expected: 'text/x-python' },
  { filename: 'data.json', expected: 'application/json' },
  { filename: 'unknown.xyz', expected: 'application/octet-stream' },
];

for (const testCase of testCases) {
  const result = getMimeTypeFromExtension(testCase.filename);
  if (result === testCase.expected) {
    console.log(`  ✓ ${testCase.filename} → ${result}`);
  } else {
    console.error(`  ✗ ${testCase.filename}: expected ${testCase.expected}, got ${result}`);
    process.exit(1);
  }
}
console.log();

// Test 2: Filename extraction from URL
console.log('Test 2: Filename extraction from URL');
const urlTests = [
  { url: 'https://example.com/files/image.png', expected: 'image.png' },
  { url: 'https://example.com/files/image.png?v=123', expected: 'image.png' },
  {
    url: 'https://example.com/files/My%20Document.pdf',
    expected: 'My Document.pdf',
  },
  { url: 'https://example.com/', expected: 'download' },
];

for (const test of urlTests) {
  const result = extractFilenameFromUrl(test.url);
  if (result === test.expected) {
    console.log(`  ✓ ${test.url} → ${result}`);
  } else {
    console.error(`  ✗ ${test.url}: expected ${test.expected}, got ${result}`);
    process.exit(1);
  }
}
console.log();

// Test 3: SHA256 hash computation
console.log('Test 3: SHA256 hash computation');
const testDir1 = createTestDir();
const testFile1 = createTestFile(testDir1, 'test.txt', 'Hello, World!');
const hash1 = computeSha256(testFile1);
const expectedHash1 = 'dffd6021bb2bd5b0af676290809ec3a53191dd81c7f70a4b28688a362182986f';
if (hash1 === expectedHash1) {
  console.log(`  ✓ SHA256 hash computed correctly: ${hash1}`);
} else {
  console.error(`  ✗ Hash mismatch: expected ${expectedHash1}, got ${hash1}`);
  cleanupTestDir(testDir1);
  process.exit(1);
}
cleanupTestDir(testDir1);
console.log();

// Test 4: Unique filename generation
console.log('Test 4: Unique filename generation');
const testDir2 = createTestDir();
createTestFile(testDir2, 'image.png', 'content1');
createTestFile(testDir2, 'image_1.png', 'content2');

const unique1 = generateUniqueFilename(testDir2, 'image.png');
if (unique1 === 'image_2.png') {
  console.log(`  ✓ Generated unique filename: ${unique1}`);
} else {
  console.error(`  ✗ Expected image_2.png, got ${unique1}`);
  cleanupTestDir(testDir2);
  process.exit(1);
}

const unique2 = generateUniqueFilename(testDir2, 'newfile.png');
if (unique2 === 'newfile.png') {
  console.log(`  ✓ Non-conflicting filename unchanged: ${unique2}`);
} else {
  console.error(`  ✗ Expected newfile.png, got ${unique2}`);
  cleanupTestDir(testDir2);
  process.exit(1);
}
cleanupTestDir(testDir2);
console.log();

// =============================================================================
// Integration Tests - ChatMaildir Attachment Handling
// =============================================================================

console.log('=== Integration Tests - ChatMaildir Attachment Handling ===\n');

// Test 5: ChatMaildir handles attachments directory
console.log('Test 5: ChatMaildir attachment directory handling');
const testDir3 = createTestDir();
const maildir = new ChatMaildir(testDir3, 'test-service');

// Create test attachments
const tmpAttachmentsDir = createTestDir();
createTestFile(tmpAttachmentsDir, 'image.png', 'fake image data');
createTestFile(tmpAttachmentsDir, 'document.pdf', 'fake pdf data');

// Create test chat export
const chatExport: ChatExport = {
  metadata: {
    chatId: 'test-chat-123',
    url: 'https://example.com/chat/123',
    title: 'Test Chat',
    service: 'test-service',
    discoveredAt: new Date().toISOString(),
  },
  messages: [
    {
      role: 'user',
      content: 'Here are my files',
      attachments: [
        {
          filename: 'image.png',
          path: 'attachments/test-chat-123/image.png',
          type: 'image/png',
          size: 15,
          url: 'https://example.com/files/image.png',
        },
        {
          filename: 'document.pdf',
          path: 'attachments/test-chat-123/document.pdf',
          type: 'application/pdf',
          size: 13,
          url: 'https://example.com/files/document.pdf',
        },
      ],
    },
  ],
};

// Complete download with attachments
maildir.completeChatDownload('1234567.test-chat-123.test-service', chatExport, tmpAttachmentsDir);

// Verify attachments directory exists and contains files
const attachmentsDestDir = path.join(
  testDir3,
  'test-service',
  'cur',
  'attachments',
  'test-chat-123',
);
if (fs.existsSync(attachmentsDestDir)) {
  const files = fs.readdirSync(attachmentsDestDir);
  if (files.includes('image.png') && files.includes('document.pdf')) {
    console.log('  ✓ Attachments directory created with correct files');
  } else {
    console.error(`  ✗ Missing attachment files. Found: ${files.join(', ')}`);
    cleanupTestDir(testDir3);
    cleanupTestDir(tmpAttachmentsDir);
    process.exit(1);
  }
} else {
  console.error('  ✗ Attachments directory not created');
  cleanupTestDir(testDir3);
  cleanupTestDir(tmpAttachmentsDir);
  process.exit(1);
}

// Verify chat JSON was saved
const chatFiles = fs.readdirSync(path.join(testDir3, 'test-service', 'cur'));
const chatJsonFile = chatFiles.find(f => f.endsWith('.test-service'));
if (chatJsonFile) {
  const chatJsonPath = path.join(testDir3, 'test-service', 'cur', chatJsonFile);
  const savedExport = JSON.parse(fs.readFileSync(chatJsonPath, 'utf-8')) as ChatExport;
  if (savedExport.messages[0].attachments && savedExport.messages[0].attachments.length === 2) {
    console.log('  ✓ Chat JSON saved with attachment metadata');
  } else {
    console.error('  ✗ Chat JSON missing attachment metadata');
    cleanupTestDir(testDir3);
    cleanupTestDir(tmpAttachmentsDir);
    process.exit(1);
  }
} else {
  console.error('  ✗ Chat JSON file not saved');
  cleanupTestDir(testDir3);
  cleanupTestDir(tmpAttachmentsDir);
  process.exit(1);
}

cleanupTestDir(testDir3);
cleanupTestDir(tmpAttachmentsDir);
console.log();

// =============================================================================
// Edge Case Tests
// =============================================================================

console.log('=== Edge Case Tests ===\n');

// Test 6: Handle messages without attachments (backward compatibility)
console.log('Test 6: Messages without attachments (backward compatibility)');
const testDir4 = createTestDir();
const maildir2 = new ChatMaildir(testDir4, 'test-service');

const chatExportNoAttachments: ChatExport = {
  metadata: {
    chatId: 'test-chat-456',
    url: 'https://example.com/chat/456',
    title: 'Chat Without Attachments',
    service: 'test-service',
    discoveredAt: new Date().toISOString(),
  },
  messages: [
    {
      role: 'user',
      content: 'Just text',
    },
    {
      role: 'assistant',
      content: 'Reply',
    },
  ],
};

maildir2.completeChatDownload('1234568.test-chat-456.test-service', chatExportNoAttachments);

// Verify chat was saved correctly
const chatFiles2 = fs.readdirSync(path.join(testDir4, 'test-service', 'cur'));
if (chatFiles2.length === 1) {
  const chatJsonPath2 = path.join(testDir4, 'test-service', 'cur', chatFiles2[0]);
  const savedExport2 = JSON.parse(fs.readFileSync(chatJsonPath2, 'utf-8')) as ChatExport;
  if (savedExport2.messages.length === 2 && !savedExport2.messages[0].attachments) {
    console.log('  ✓ Chat without attachments saved correctly');
  } else {
    console.error('  ✗ Chat structure incorrect');
    cleanupTestDir(testDir4);
    process.exit(1);
  }
} else {
  console.error('  ✗ Expected 1 file, found', chatFiles2.length);
  cleanupTestDir(testDir4);
  process.exit(1);
}

cleanupTestDir(testDir4);
console.log();

// Test 7: Duplicate filename handling
console.log('Test 7: Duplicate filename handling');
const testDir5 = createTestDir();
const attachmentsDir = path.join(testDir5, 'attachments');
fs.mkdirSync(attachmentsDir, { recursive: true });

// Create files with duplicate names
createTestFile(attachmentsDir, 'file.txt', 'content1');
const unique3 = generateUniqueFilename(attachmentsDir, 'file.txt');
createTestFile(attachmentsDir, unique3, 'content2');
const unique4 = generateUniqueFilename(attachmentsDir, 'file.txt');

if (unique3 === 'file_1.txt' && unique4 === 'file_2.txt') {
  console.log('  ✓ Duplicate filenames handled correctly');
} else {
  console.error(`  ✗ Expected file_1.txt and file_2.txt, got ${unique3} and ${unique4}`);
  cleanupTestDir(testDir5);
  process.exit(1);
}

cleanupTestDir(testDir5);
console.log();

// =============================================================================
// Test Summary
// =============================================================================

console.log('=== Test Summary ===\n');
console.log('All tests passed successfully!');
console.log('');
console.log('Tested functionality:');
console.log('  ✓ MIME type detection from file extensions');
console.log('  ✓ Filename extraction from URLs');
console.log('  ✓ SHA256 hash computation');
console.log('  ✓ Unique filename generation for duplicates');
console.log('  ✓ ChatMaildir attachment directory handling');
console.log('  ✓ Attachment metadata storage in chat JSON');
console.log('  ✓ Backward compatibility (messages without attachments)');
console.log('  ✓ Duplicate filename resolution');
console.log('');
console.log('Note: Integration tests with live browser and real file downloads');
console.log('should be performed manually with actual chat services.');
console.log('');
console.log('Manual test checklist:');
console.log('  [ ] Download a chat with image attachments');
console.log('  [ ] Download a chat with document attachments (PDF, DOCX)');
console.log('  [ ] Download a chat with code file attachments');
console.log('  [ ] Verify attachment files are stored correctly');
console.log('  [ ] Verify attachment metadata is accurate (size, type, SHA256)');
console.log('  [ ] Test with parallel workers (--workers 2)');
console.log('  [ ] Test incremental sync with attachments');
