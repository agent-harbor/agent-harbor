#!/usr/bin/env npx tsx
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Metadata Extraction Smoke Test
 *
 * Validates that metadata extraction interfaces and utilities are correctly implemented.
 * This doesn't require browser/network access - just validates TypeScript contracts
 * and basic functionality.
 *
 * Tests verify:
 * - Interface definitions are correct
 * - Utility functions are properly exported
 * - Service adapters implement extractMetadata method
 * - Backward compatibility (messages without metadata work)
 * - Basic citation extraction works
 */

import type {
  MessageMetadata,
  SourceReference,
  Citation,
  ToolInvocation,
  ChatMessage,
  IChatServiceAdapter,
} from './chat-export-interfaces';
import {
  extractInlineCitations,
  THINKING_INDICATORS,
  SOURCE_INDICATORS,
  CITATION_PATTERNS,
} from './metadata-extractor';
import { ChatGPTAdapter } from './extractors/chatgpt-adapter';
import { ClaudeAdapter } from './extractors/claude-adapter';
import { GeminiAdapter } from './extractors/gemini-adapter';
import { GrokAdapter } from './extractors/grok-adapter';

console.log('Testing metadata extraction interfaces...\n');

let allPassed = true;

// =============================================================================
// Test 1: Interface Definitions
// =============================================================================

console.log('1. Testing interface definitions...');

try {
  // Test MessageMetadata interface
  const metadata: MessageMetadata = {
    thinking: 'Test thinking',
    sources: [{ url: 'https://example.com', title: 'Example' }],
    searches: ['test query'],
    tools: [{ name: 'web_search' }],
    citations: [{ text: '[1]', source: 0, position: 10 }],
  };

  if (
    !metadata.thinking ||
    !metadata.sources ||
    !metadata.searches ||
    !metadata.tools ||
    !metadata.citations
  ) {
    throw new Error('MessageMetadata fields not working');
  }
  console.log('  ✓ MessageMetadata interface works');

  // Test SourceReference interface
  const source: SourceReference = {
    url: 'https://example.com/article',
    title: 'Article Title',
    snippet: 'Relevant excerpt...',
    position: 1,
    accessedAt: new Date().toISOString(),
  };

  if (!source.url || !source.title) {
    throw new Error('SourceReference fields not working');
  }
  console.log('  ✓ SourceReference interface works');

  // Test ToolInvocation interface
  const tool: ToolInvocation = {
    name: 'web_search',
    input: { query: 'test' },
    output: ['result 1', 'result 2'],
    timestamp: new Date().toISOString(),
  };

  if (!tool.name || !tool.input) {
    throw new Error('ToolInvocation fields not working');
  }
  console.log('  ✓ ToolInvocation interface works');

  // Test Citation interface
  const citation: Citation = {
    text: '[1]',
    source: 0,
    position: 42,
  };

  if (!citation.text || citation.source === undefined) {
    throw new Error('Citation fields not working');
  }
  console.log('  ✓ Citation interface works');

  // Test ChatMessage with metadata
  const messageWithMetadata: ChatMessage = {
    role: 'assistant',
    content: 'Based on my research [1], I found...',
    metadata: {
      thinking: 'Let me search for information...',
      sources: [{ url: 'https://example.com' }],
    },
  };

  if (!messageWithMetadata.metadata || !messageWithMetadata.metadata.thinking) {
    throw new Error('ChatMessage.metadata not working');
  }
  console.log('  ✓ ChatMessage with metadata works');

  // Test ChatMessage without metadata (backward compatibility)
  const messageWithoutMetadata: ChatMessage = {
    role: 'user',
    content: 'Hello, how are you?',
  };

  if (messageWithoutMetadata.metadata !== undefined) {
    throw new Error('ChatMessage.metadata should be optional');
  }
  console.log('  ✓ ChatMessage without metadata works (backward compatible)');
} catch (error) {
  console.error('  ✗ Interface definition test failed:', error);
  allPassed = false;
}

// =============================================================================
// Test 2: Utility Exports
// =============================================================================

console.log('\n2. Testing utility exports...');

try {
  // Test that indicator constants are exported
  if (
    !THINKING_INDICATORS ||
    !THINKING_INDICATORS.textPatterns ||
    THINKING_INDICATORS.textPatterns.length === 0
  ) {
    throw new Error('THINKING_INDICATORS not properly exported');
  }
  console.log('  ✓ THINKING_INDICATORS exported');

  if (
    !SOURCE_INDICATORS ||
    !SOURCE_INDICATORS.textPatterns ||
    SOURCE_INDICATORS.textPatterns.length === 0
  ) {
    throw new Error('SOURCE_INDICATORS not properly exported');
  }
  console.log('  ✓ SOURCE_INDICATORS exported');

  if (!CITATION_PATTERNS || !CITATION_PATTERNS.squareBrackets) {
    throw new Error('CITATION_PATTERNS not properly exported');
  }
  console.log('  ✓ CITATION_PATTERNS exported');

  // Test extractInlineCitations function
  if (typeof extractInlineCitations !== 'function') {
    throw new Error('extractInlineCitations is not a function');
  }
  console.log('  ✓ extractInlineCitations exported');
} catch (error) {
  console.error('  ✗ Utility export test failed:', error);
  allPassed = false;
}

// =============================================================================
// Test 3: Citation Extraction
// =============================================================================

console.log('\n3. Testing citation extraction...');

try {
  // Test square bracket citations
  const content1 = 'Based on my research [1], I found that [2] shows...';
  const citations1 = extractInlineCitations(content1);

  if (citations1.length !== 2) {
    throw new Error(`Expected 2 citations, got ${citations1.length}`);
  }
  if (citations1[0].text !== '[1]' || citations1[0].source !== 0) {
    throw new Error('First citation incorrect');
  }
  if (citations1[1].text !== '[2]' || citations1[1].source !== 1) {
    throw new Error('Second citation incorrect');
  }
  console.log('  ✓ Square bracket citations extracted correctly');

  // Test with no citations
  const content2 = 'Message with no citations at all.';
  const citations2 = extractInlineCitations(content2);

  if (citations2.length !== 0) {
    throw new Error('Should return empty array for content without citations');
  }
  console.log('  ✓ Empty citation array for content without citations');

  // Test citation positions
  const content3 = 'Start [1] middle [2] end [3]';
  const citations3 = extractInlineCitations(content3);

  if (citations3.length !== 3) {
    throw new Error(`Expected 3 citations, got ${citations3.length}`);
  }
  if (
    citations3[0].position === undefined ||
    citations3[1].position === undefined ||
    citations3[2].position === undefined
  ) {
    throw new Error('Citations should have positions');
  }
  if (
    citations3[0].position! >= citations3[1].position! ||
    citations3[1].position! >= citations3[2].position!
  ) {
    throw new Error('Citation positions should increase');
  }
  console.log('  ✓ Citation positions tracked correctly');
} catch (error) {
  console.error('  ✗ Citation extraction test failed:', error);
  allPassed = false;
}

// =============================================================================
// Test 4: Adapter Implementations
// =============================================================================

console.log('\n4. Testing adapter implementations...');

const adapters: IChatServiceAdapter[] = [
  new ChatGPTAdapter(),
  new ClaudeAdapter(),
  new GeminiAdapter(),
  new GrokAdapter(),
];

for (const adapter of adapters) {
  const name = adapter.config.name;

  try {
    // Check that extractMetadata method exists
    if (typeof adapter.extractMetadata !== 'function') {
      throw new Error(`${name} adapter is missing extractMetadata method`);
    }
    console.log(`  ✓ ${name} adapter has extractMetadata method`);

    // Verify method signature (accepts page and messageElement)
    const methodString = adapter.extractMetadata.toString();
    if (!methodString.includes('page') || !methodString.includes('messageElement')) {
      console.warn(`  ⚠ ${name} adapter extractMetadata signature may be incorrect`);
    }
  } catch (error) {
    console.error(`  ✗ ${name} adapter test failed:`, error);
    allPassed = false;
  }
}

// =============================================================================
// Test 5: Backward Compatibility
// =============================================================================

console.log('\n5. Testing backward compatibility...');

try {
  // Test that messages without metadata are valid
  const oldStyleMessage: ChatMessage = {
    role: 'user',
    content: 'Test message',
  };

  if (oldStyleMessage.metadata !== undefined) {
    throw new Error('metadata should be undefined for old-style messages');
  }
  console.log('  ✓ Messages without metadata are valid');

  // Test partial metadata
  const partialMetadataMessage: ChatMessage = {
    role: 'assistant',
    content: 'Test response',
    metadata: {
      thinking: 'Test thinking',
      // Other fields omitted
    },
  };

  if (!partialMetadataMessage.metadata || !partialMetadataMessage.metadata.thinking) {
    throw new Error('Partial metadata should work');
  }
  if (partialMetadataMessage.metadata.sources !== undefined) {
    throw new Error('Omitted fields should be undefined');
  }
  console.log('  ✓ Partial metadata is valid');

  // Test empty metadata arrays
  const emptyArraysMetadata: MessageMetadata = {
    thinking: undefined,
    sources: [],
    searches: [],
    tools: [],
    citations: [],
  };

  if (emptyArraysMetadata.thinking !== undefined) {
    throw new Error('undefined thinking should be allowed');
  }
  if (!Array.isArray(emptyArraysMetadata.sources) || emptyArraysMetadata.sources.length !== 0) {
    throw new Error('Empty arrays should be valid');
  }
  console.log('  ✓ Empty metadata arrays are valid');
} catch (error) {
  console.error('  ✗ Backward compatibility test failed:', error);
  allPassed = false;
}

// =============================================================================
// Summary
// =============================================================================

console.log('');
if (allPassed) {
  console.log('✓ All metadata extraction tests passed!');
  console.log('\nNote: These are smoke tests that validate interfaces and basic functionality.');
  console.log('Full browser-based extraction tests require live chat sessions and should be');
  console.log('tested manually or with integration tests.');
  process.exit(0);
} else {
  console.error('✗ Some metadata extraction tests failed');
  process.exit(1);
}
