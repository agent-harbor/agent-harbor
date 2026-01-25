#!/usr/bin/env npx ts-node --esm
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Smoke test to verify adapter interfaces are correctly implemented
 * This doesn't require browser/network access - just validates TypeScript contracts
 */

import type { IChatServiceAdapter } from './chat-export-interfaces.js';
import { ChatGPTAdapter } from './extractors/chatgpt-adapter.js';
import { ClaudeAdapter } from './extractors/claude-adapter.js';
import { GeminiAdapter } from './extractors/gemini-adapter.js';
import { GrokAdapter } from './extractors/grok-adapter.js';

// Test that all adapters implement the interface correctly
const adapters: IChatServiceAdapter[] = [
  new ChatGPTAdapter(),
  new ClaudeAdapter(),
  new GeminiAdapter(),
  new GrokAdapter(),
];

console.log('Testing adapter interface compliance...\n');

let allPassed = true;

for (const adapter of adapters) {
  const name = adapter.config.name;
  console.log(`Testing ${name} adapter...`);

  // Check required properties
  if (!adapter.config) {
    console.error(`  ✗ Missing config`);
    allPassed = false;
    continue;
  }

  // Check required methods exist
  const requiredMethods = ['listChats', 'extractMessages', 'loadAndExtractMessages'];
  for (const method of requiredMethods) {
    if (typeof (adapter as any)[method] !== 'function') {
      console.error(`  ✗ Missing method: ${method}`);
      console.error(
        `     Available methods: ${Object.getOwnPropertyNames(Object.getPrototypeOf(adapter)).join(', ')}`,
      );
      allPassed = false;
    }
  }

  // Check config properties
  const requiredConfigProps = ['name', 'url', 'chatLinkSelector', 'chatUrlPattern'];
  for (const prop of requiredConfigProps) {
    if (!(adapter.config as any)[prop]) {
      console.error(`  ✗ Missing config.${prop}`);
      allPassed = false;
    }
  }

  console.log(`  ✓ ${name} adapter interface valid`);
}

console.log('');

if (allPassed) {
  console.log('✓ All adapters implement IChatServiceAdapter correctly');
  process.exit(0);
} else {
  console.error('✗ Some adapters have interface issues');
  process.exit(1);
}
