#!/usr/bin/env npx tsx
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Canvas/Artifacts Extraction Tests
 *
 * Tests the canvas/artifact extraction functionality for all service adapters.
 * Verifies:
 * - Interface definitions (CanvasMetadata, CanvasReference)
 * - Canvas extractor utility functions
 * - File extension mapping
 * - Filename generation
 * - Storage structure
 * - Service adapter implementations
 *
 * Note: These are unit tests with mock data. Live testing would require
 * actual browser automation with authenticated sessions.
 */

import * as assert from 'assert';
import * as fs from 'fs';
import * as path from 'path';
import { CanvasExtractor } from './canvas-extractor.js';
import type { CanvasMetadata, CanvasReference } from './chat-export-interfaces.js';

// Test output directory
const TEST_OUTPUT_DIR = path.join(__dirname, '../test-output/canvas-tests');

/**
 * Test suite for Canvas Extractor utility
 */
function testCanvasExtractor(): void {
  console.log('\n=== Testing CanvasExtractor Utility ===\n');

  // Test 1: File extension mapping
  console.log('Test 1: File extension mapping');
  const testCases = [
    { type: 'javascript', expected: 'js' },
    { type: 'JavaScript', expected: 'js' }, // Case-insensitive
    { type: 'python', expected: 'py' },
    { type: 'markdown', expected: 'md' },
    { type: 'html', expected: 'html' },
    { type: 'react', expected: 'jsx' },
    { type: 'mermaid', expected: 'mmd' },
    { type: 'svg', expected: 'svg' },
    { type: 'typescript', expected: 'ts' },
    { type: 'unknown-type', expected: 'txt' }, // Default fallback
  ];

  for (const { type, expected } of testCases) {
    const ext = CanvasExtractor.getExtension(type);
    assert.strictEqual(ext, expected, `Extension for ${type} should be ${expected}, got ${ext}`);
    console.log(`  ✓ ${type} → .${ext}`);
  }

  // Test 2: Filename generation
  console.log('\nTest 2: Filename generation');
  const filenameTests = [
    {
      index: 1,
      type: 'javascript',
      version: undefined,
      expected: 'canvas-001.js',
    },
    {
      index: 1,
      type: 'javascript',
      version: 1,
      expected: 'canvas-001.js',
    },
    {
      index: 1,
      type: 'javascript',
      version: 2,
      expected: 'canvas-001-v2.js',
    },
    {
      index: 10,
      type: 'python',
      version: undefined,
      expected: 'canvas-010.py',
    },
    {
      index: 100,
      type: 'markdown',
      version: 5,
      expected: 'canvas-100-v5.md',
    },
  ];

  for (const { index, type, version, expected } of filenameTests) {
    const filename = CanvasExtractor.generateFilename(index, type, version);
    assert.strictEqual(filename, expected, `Filename should be ${expected}, got ${filename}`);
    console.log(`  ✓ canvas-${index}, ${type}, v${version || 1} → ${filename}`);
  }

  // Test 3: Canvas ID generation
  console.log('\nTest 3: Canvas ID generation');
  const idTests = [
    { index: 1, expected: 'canvas-001' },
    { index: 5, expected: 'canvas-005' },
    { index: 42, expected: 'canvas-042' },
    { index: 100, expected: 'canvas-100' },
  ];

  for (const { index, expected } of idTests) {
    const id = CanvasExtractor.generateCanvasId(index);
    assert.strictEqual(id, expected, `Canvas ID should be ${expected}, got ${id}`);
    console.log(`  ✓ Index ${index} → ${id}`);
  }

  // Test 4: Convert CanvasMetadata to CanvasReference
  console.log('\nTest 4: CanvasMetadata to CanvasReference conversion');

  const metadata: CanvasMetadata = {
    id: 'canvas-001',
    type: 'javascript',
    content: 'console.log("Hello, World!");',
    language: 'javascript',
    version: 1,
    createdAt: new Date().toISOString(),
  };

  const reference = CanvasExtractor.toReference(metadata, 'test-chat-id', 1);

  assert.strictEqual(reference.id, 'canvas-001');
  assert.strictEqual(reference.type, 'javascript');
  assert.strictEqual(reference.path, 'canvas/test-chat-id/canvas-001.js');
  assert.strictEqual(reference.versions, undefined); // Version 1 has no history
  console.log('  ✓ Single version conversion works');

  // Test with multiple versions
  const metadataV3: CanvasMetadata = {
    id: 'canvas-002',
    type: 'python',
    content: 'print("Version 3")',
    version: 3,
    createdAt: new Date().toISOString(),
  };

  const referenceV3 = CanvasExtractor.toReference(metadataV3, 'test-chat-id', 2);

  assert.strictEqual(referenceV3.id, 'canvas-002');
  assert.strictEqual(referenceV3.versions?.length, 3);
  assert.strictEqual(referenceV3.versions?.[0].version, 1);
  assert.strictEqual(referenceV3.versions?.[0].path, 'canvas/test-chat-id/canvas-002.py');
  assert.strictEqual(referenceV3.versions?.[2].version, 3);
  assert.strictEqual(referenceV3.versions?.[2].path, 'canvas/test-chat-id/canvas-002-v3.py');
  console.log('  ✓ Multi-version conversion works');

  // Test 5: Save canvas to file
  console.log('\nTest 5: Save canvas content to file');

  // Ensure test output directory exists
  if (fs.existsSync(TEST_OUTPUT_DIR)) {
    fs.rmSync(TEST_OUTPUT_DIR, { recursive: true, force: true });
  }
  fs.mkdirSync(TEST_OUTPUT_DIR, { recursive: true });

  const testMetadata: CanvasMetadata = {
    id: 'canvas-test',
    type: 'javascript',
    content: '// Test JavaScript code\nconsole.log("Test canvas content");',
    language: 'javascript',
    version: 1,
    createdAt: new Date().toISOString(),
  };

  const savedPath = CanvasExtractor.saveCanvas(
    TEST_OUTPUT_DIR,
    'TestService',
    'test-chat-123',
    testMetadata,
    1,
  );

  const expectedPath = 'canvas/test-chat-123/canvas-001.js';
  assert.strictEqual(savedPath, expectedPath);

  const fullPath = path.join(TEST_OUTPUT_DIR, 'TestService', 'cur', expectedPath);
  assert.strictEqual(fs.existsSync(fullPath), true, 'Canvas file should exist');

  const savedContent = fs.readFileSync(fullPath, 'utf-8');
  assert.strictEqual(savedContent, testMetadata.content, 'Content should match');
  console.log(`  ✓ Canvas saved to ${savedPath}`);

  // Test 6: Save multiple canvas documents
  console.log('\nTest 6: Save multiple canvas documents');

  const multipleCanvases: CanvasMetadata[] = [
    {
      id: 'canvas-001',
      type: 'python',
      content: 'print("First canvas")',
      createdAt: new Date().toISOString(),
    },
    {
      id: 'canvas-002',
      type: 'html',
      content: '<h1>Second canvas</h1>',
      createdAt: new Date().toISOString(),
    },
    {
      id: 'canvas-003',
      type: 'markdown',
      content: '# Third canvas\n\nMarkdown content here.',
      createdAt: new Date().toISOString(),
    },
  ];

  const references = CanvasExtractor.saveMultiple(
    TEST_OUTPUT_DIR,
    'TestService',
    'test-chat-456',
    multipleCanvases,
  );

  assert.strictEqual(references.length, 3, 'Should have 3 references');
  assert.strictEqual(references[0].path, 'canvas/test-chat-456/canvas-001.py');
  assert.strictEqual(references[1].path, 'canvas/test-chat-456/canvas-002.html');
  assert.strictEqual(references[2].path, 'canvas/test-chat-456/canvas-003.md');

  console.log('  ✓ Multiple canvases saved successfully');

  // Verify all files exist
  for (let i = 0; i < references.length; i++) {
    const fullPath = path.join(TEST_OUTPUT_DIR, 'TestService', 'cur', references[i].path);
    assert.strictEqual(fs.existsSync(fullPath), true, `Canvas ${i + 1} should exist`);
    console.log(`  ✓ Canvas ${i + 1} verified: ${references[i].path}`);
  }

  // Test 7: Canvas indicator detection
  console.log('\nTest 7: Canvas indicator detection');

  const testElements = [
    {
      innerHTML: '<button>Open in Canvas</button>',
      textContent: 'Open in Canvas',
      shouldDetect: true,
    },
    {
      innerHTML: '<div>View Artifact</div>',
      textContent: 'View Artifact',
      shouldDetect: true,
    },
    {
      innerHTML: '<p>Regular message content</p>',
      textContent: 'Regular message content',
      shouldDetect: false,
    },
    {
      innerHTML: '<div class="canvas-editor">Content</div>',
      textContent: 'Content',
      shouldDetect: true,
    },
  ];

  for (const element of testElements) {
    const hasCanvas = CanvasExtractor.hasCanvasIndicators(element);
    assert.strictEqual(
      hasCanvas,
      element.shouldDetect,
      `Detection should be ${element.shouldDetect} for: ${element.textContent}`,
    );
    console.log(
      `  ${hasCanvas ? '✓' : '✗'} "${element.textContent}" → ${hasCanvas ? 'detected' : 'not detected'}`,
    );
  }

  console.log('\n✓ All CanvasExtractor tests passed!\n');
}

/**
 * Test interface definitions
 */
function testInterfaces(): void {
  console.log('\n=== Testing Interface Definitions ===\n');

  // Test CanvasMetadata structure
  console.log('Test 1: CanvasMetadata interface');
  const canvasMetadata: CanvasMetadata = {
    id: 'test-canvas',
    type: 'javascript',
    content: 'console.log("test");',
    title: 'Test Canvas',
    language: 'javascript',
    version: 1,
    createdAt: new Date().toISOString(),
    updatedAt: new Date().toISOString(),
  };
  assert.strictEqual(typeof canvasMetadata.id, 'string');
  assert.strictEqual(typeof canvasMetadata.type, 'string');
  assert.strictEqual(typeof canvasMetadata.content, 'string');
  console.log('  ✓ CanvasMetadata structure valid');

  // Test CanvasReference structure
  console.log('\nTest 2: CanvasReference interface');
  const canvasReference: CanvasReference = {
    id: 'test-canvas',
    type: 'javascript',
    path: 'canvas/chatid/canvas-001.js',
    versions: [
      { version: 1, path: 'canvas/chatid/canvas-001.js' },
      { version: 2, path: 'canvas/chatid/canvas-001-v2.js' },
    ],
  };
  assert.strictEqual(typeof canvasReference.id, 'string');
  assert.strictEqual(typeof canvasReference.type, 'string');
  assert.strictEqual(typeof canvasReference.path, 'string');
  assert.strictEqual(Array.isArray(canvasReference.versions), true);
  console.log('  ✓ CanvasReference structure valid');

  console.log('\n✓ All interface tests passed!\n');
}

/**
 * Test storage structure
 */
function testStorageStructure(): void {
  console.log('\n=== Testing Storage Structure ===\n');

  const baseDir = path.join(TEST_OUTPUT_DIR, 'storage-test');
  const service = 'TestService';
  const chatId = 'test-chat-789';

  // Clean up if exists
  if (fs.existsSync(baseDir)) {
    fs.rmSync(baseDir, { recursive: true, force: true });
  }

  // Create test canvas
  const canvas: CanvasMetadata = {
    id: 'canvas-001',
    type: 'markdown',
    content: '# Test Document\n\nThis is a test.',
    createdAt: new Date().toISOString(),
  };

  CanvasExtractor.saveCanvas(baseDir, service, chatId, canvas, 1);

  // Verify directory structure
  const expectedDirs = [
    path.join(baseDir, service),
    path.join(baseDir, service, 'cur'),
    path.join(baseDir, service, 'cur', 'canvas'),
    path.join(baseDir, service, 'cur', 'canvas', chatId),
  ];

  for (const dir of expectedDirs) {
    assert.strictEqual(
      fs.existsSync(dir),
      true,
      `Directory should exist: ${path.relative(baseDir, dir)}`,
    );
    console.log(`  ✓ ${path.relative(baseDir, dir)}/`);
  }

  // Verify file exists
  const canvasFile = path.join(baseDir, service, 'cur', 'canvas', chatId, 'canvas-001.md');
  assert.strictEqual(fs.existsSync(canvasFile), true, 'Canvas file should exist');
  console.log(`  ✓ ${path.relative(baseDir, canvasFile)}`);

  // Verify file content
  const content = fs.readFileSync(canvasFile, 'utf-8');
  assert.strictEqual(content, canvas.content);
  console.log('  ✓ File content matches');

  console.log('\n✓ Storage structure tests passed!\n');
}

/**
 * Main test runner
 */
function runTests(): void {
  console.log('\n╔════════════════════════════════════════════════╗');
  console.log('║  Canvas/Artifacts Extraction Test Suite       ║');
  console.log('╚════════════════════════════════════════════════╝');

  try {
    testInterfaces();
    testCanvasExtractor();
    testStorageStructure();

    console.log('\n╔════════════════════════════════════════════════╗');
    console.log('║  ✓ ALL TESTS PASSED                           ║');
    console.log('╚════════════════════════════════════════════════╝\n');

    console.log('Test artifacts saved to:', TEST_OUTPUT_DIR);

    process.exit(0);
  } catch (error) {
    console.error('\n✗ TEST FAILED:', error);
    process.exit(1);
  }
}

// Run tests if executed directly
if (require.main === module) {
  runTests();
}
