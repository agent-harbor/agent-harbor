#!/usr/bin/env npx ts-node --esm
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Quick test to verify DeepSeek adapter implements the interface correctly
 */

import { DeepSeekAdapter } from './extractors/deepseek-adapter.js';
import type { IChatServiceAdapter } from './chat-export-interfaces.js';

function testAdapterInterface() {
  console.log('Testing DeepSeek adapter interface implementation...');

  const adapter: IChatServiceAdapter = new DeepSeekAdapter();

  // Check config is defined
  console.log('✓ Config defined:', adapter.config.name);
  console.log('  URL:', adapter.config.url);
  console.log('  Chat link selector:', adapter.config.chatLinkSelector);
  console.log('  Chat URL pattern:', adapter.config.chatUrlPattern);

  // Check required methods exist
  const requiredMethods = ['listChats', 'extractMessages', 'loadAndExtractMessages'];

  for (const method of requiredMethods) {
    if (typeof (adapter as any)[method] === 'function') {
      console.log(`✓ Required method exists: ${method}`);
    } else {
      console.error(`✗ Missing required method: ${method}`);
      process.exit(1);
    }
  }

  // Check optional methods exist
  const optionalMethods = ['extractAttachments', 'extractCanvas', 'extractMetadata', 'detectEdits'];

  for (const method of optionalMethods) {
    if (typeof (adapter as any)[method] === 'function') {
      console.log(`✓ Optional method exists: ${method}`);
    } else {
      console.log(`  Optional method not implemented: ${method}`);
    }
  }

  console.log('\n✅ DeepSeek adapter interface test passed!');
  console.log('\nNext steps:');
  console.log('1. Manually log in to https://chat.deepseek.com');
  console.log('2. Use browser dev tools to verify/update selectors');
  console.log('3. Test with: npx ts-node scripts/chat-sync.ts discover deepseek');
  console.log('4. Run full export: npx ts-node scripts/chat-sync.ts sync deepseek');
}

testAdapterInterface();
