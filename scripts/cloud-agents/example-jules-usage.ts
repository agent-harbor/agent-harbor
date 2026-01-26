#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Jules Cloud Adapter - Usage Example
 *
 * This script demonstrates how to use the Jules Cloud Adapter for
 * asynchronous cloud-based coding tasks.
 *
 * Prerequisites:
 * 1. Install Jules CLI: npm install -g @google/jules
 * 2. Authenticate: jules auth login
 * 3. Connect repository: jules remote connect --repo username/repo
 *
 * Usage:
 *   node scripts/cloud-agents/example-jules-usage.js
 *   # or
 *   tsx scripts/cloud-agents/example-jules-usage.ts
 */

import { JulesCloudAdapter } from './jules-cloud-adapter.js';
import { CloudCodingAgentError } from '../cloud-coding-interfaces.js';

async function main(): Promise<void> {
  console.log('Jules Cloud Adapter - Usage Example');
  console.log('='.repeat(60));

  // Create adapter instance
  const jules = new JulesCloudAdapter();

  // Step 1: Check if Jules CLI is installed
  console.log('\n1. Checking if Jules CLI is installed...');
  const isInstalled = await jules.isInstalled();
  if (!isInstalled) {
    console.error('❌ Jules CLI is not installed');
    console.error('   Install with: npm install -g @google/jules');
    process.exit(1);
  }
  console.log('✓ Jules CLI is installed');

  // Step 2: Check authentication
  console.log('\n2. Checking authentication...');
  const isAuthenticated = await jules.isAuthenticated();
  if (!isAuthenticated) {
    console.error('❌ Not authenticated with Jules');
    console.error('   Authenticate with: jules auth login');
    process.exit(1);
  }
  console.log('✓ Authenticated with Jules');

  // Step 3: List existing tasks
  console.log('\n3. Listing existing tasks...');
  try {
    const tasks = await jules.listTasks();
    if (tasks.length === 0) {
      console.log('   No existing tasks found');
    } else {
      console.log(`   Found ${tasks.length} task(s):`);
      for (const task of tasks) {
        console.log(`   - ${task.sessionId}: ${task.repo} (${task.status})`);
        if (task.prUrl) {
          console.log(`     PR: ${task.prUrl}`);
        }
      }
    }
  } catch (error) {
    if (error instanceof CloudCodingAgentError) {
      console.error(`   Error: ${error.message} (${error.code})`);
    } else {
      console.error(`   Error: ${error}`);
    }
  }

  // Step 4: Example task submission (commented out to avoid accidental execution)
  console.log('\n4. Example task submission (disabled in example):');
  console.log('   To submit a task, uncomment the code below and modify as needed');
  console.log('');
  console.log('   Example code:');
  console.log('   ```typescript');
  console.log('   const result = await jules.submitTask({');
  console.log('     repo: "username/repo-name",');
  console.log('     prompt: "Add comprehensive unit tests for the authentication module",');
  console.log('   });');
  console.log('   console.log("Task submitted:", result.sessionId);');
  console.log('   ```');

  // Uncomment to actually submit a task:
  /*
  try {
    console.log('\n   Submitting task...');
    const result = await jules.submitTask({
      repo: 'your-username/your-repo', // Change this!
      prompt: 'Add comprehensive unit tests for the authentication module',
    });
    console.log('   ✓ Task submitted successfully');
    console.log('   Session ID:', result.sessionId);
    console.log('   Status:', result.status);
    console.log('   Branch:', result.branch);

    // Wait a bit and check status
    console.log('\n   Checking task status...');
    await new Promise(resolve => setTimeout(resolve, 2000));
    const status = await jules.getTaskStatus(result.sessionId);
    console.log('   Status:', status.status);
    if (status.progress) {
      console.log('   Progress:', status.progress);
    }
  } catch (error) {
    if (error instanceof CloudCodingAgentError) {
      console.error('   ❌ Task submission failed');
      console.error('   Error:', error.message);
      console.error('   Code:', error.code);
      if (error.details) {
        console.error('   Details:', JSON.stringify(error.details, null, 2));
      }
    } else {
      console.error('   ❌ Unexpected error:', error);
    }
  }
  */

  // Step 5: Example status check (requires session ID from previous run)
  console.log('\n5. Example status check (disabled in example):');
  console.log('   To check a task status, uncomment the code below and provide a session ID');
  console.log('');
  console.log('   Example code:');
  console.log('   ```typescript');
  console.log('   const sessionId = "ses_abc123"; // From previous task submission');
  console.log('   const status = await jules.getTaskStatus(sessionId);');
  console.log('   console.log("Status:", status.status);');
  console.log('   if (status.prUrl) {');
  console.log('     console.log("PR URL:", status.prUrl);');
  console.log('   }');
  console.log('   ```');

  // Step 6: Example results pull (requires completed session)
  console.log('\n6. Example results pull (disabled in example):');
  console.log('   To pull results from a completed task, uncomment the code below');
  console.log('');
  console.log('   Example code:');
  console.log('   ```typescript');
  console.log('   const sessionId = "ses_abc123"; // From completed task');
  console.log('   const results = await jules.pullResults(sessionId);');
  console.log('   console.log("PR URL:", results.prUrl);');
  console.log('   console.log("Branch:", results.branch);');
  console.log('   console.log("Changes:", results.changes);');
  console.log('   ```');

  console.log('\n' + '='.repeat(60));
  console.log('Example completed successfully');
  console.log('');
  console.log('Next steps:');
  console.log('1. Modify this script to submit actual tasks');
  console.log('2. Run "jules remote list" to see your tasks');
  console.log('3. Check task status with "jules remote status --session <id>"');
  console.log('4. Pull results with "jules remote pull --session <id>"');
  console.log('');
  console.log('For more information, see: docs/JULES_CLOUD_ADAPTER.md');
}

// Run main function
main().catch(error => {
  console.error('Fatal error:', error);
  process.exit(1);
});
