#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Example usage of Cursor Cloud Adapter
 *
 * This script demonstrates how to use the CursorCloudAdapter to interact with
 * Cursor's cloud coding agent through browser automation.
 *
 * Prerequisites:
 * 1. Playwright installed: npm install playwright
 * 2. Chromium browser installed: npx playwright install chromium
 * 3. Cursor account with cloud access
 * 4. Manual authentication (first time only)
 *
 * Usage:
 *   # Run with tsx
 *   npx tsx scripts/cloud-agents/example-cursor-usage.ts
 *
 *   # Or with node (if compiled)
 *   node scripts/cloud-agents/example-cursor-usage.js
 */

import { CursorCloudAdapter } from './cursor-cloud-adapter.js';
import type { TaskStatus } from '../cloud-coding-interfaces.js';

// =============================================================================
// Configuration
// =============================================================================

// Set to false to see browser window (useful for debugging and initial auth)
const HEADLESS = process.env.HEADLESS !== 'false';

// Repository to use for testing
const TEST_REPO = process.env.CURSOR_TEST_REPO || 'your-user/your-repo';

// Task prompt for testing
const TEST_PROMPT = process.env.CURSOR_TEST_PROMPT || 'Add README with project overview';

// =============================================================================
// Example Functions
// =============================================================================

/**
 * Example 1: Check if user is authenticated
 */
async function exampleCheckAuth(): Promise<boolean> {
  console.log('\n=== Example 1: Check Authentication ===\n');

  const adapter = new CursorCloudAdapter({
    headless: HEADLESS,
  });

  try {
    const isAuth = await adapter.isAuthenticated();

    if (isAuth) {
      console.log('✓ Authenticated with Cursor Cloud');
    } else {
      console.log('✗ Not authenticated');
      console.log('\nTo authenticate:');
      console.log('1. Run with HEADLESS=false to see browser');
      console.log('2. Log in to cursor.com/agents manually');
      console.log('3. Authentication will be saved for future use');
    }

    return isAuth;
  } finally {
    await adapter.cleanup();
  }
}

/**
 * Example 2: Submit a task to Cursor cloud
 */
async function exampleSubmitTask(): Promise<string | null> {
  console.log('\n=== Example 2: Submit Task ===\n');

  const adapter = new CursorCloudAdapter({
    headless: HEADLESS,
  });

  try {
    console.log(`Submitting task to repository: ${TEST_REPO}`);
    console.log(`Prompt: ${TEST_PROMPT}`);
    console.log();

    const result = await adapter.submitTask({
      repo: TEST_REPO,
      prompt: TEST_PROMPT,
    });

    console.log('✓ Task submitted successfully!');
    console.log(`  Session ID: ${result.sessionId}`);
    console.log(`  Status: ${result.status}`);
    console.log(`  Repository: ${result.repo}`);
    if (result.branch) {
      console.log(`  Branch: ${result.branch}`);
    }
    if (result.message) {
      console.log(`  Message: ${result.message}`);
    }

    return result.sessionId;
  } catch (error) {
    console.error('✗ Failed to submit task:', error);
    return null;
  } finally {
    await adapter.cleanup();
  }
}

/**
 * Example 3: Get task status
 */
async function exampleGetStatus(sessionId: string): Promise<void> {
  console.log('\n=== Example 3: Get Task Status ===\n');

  const adapter = new CursorCloudAdapter({
    headless: HEADLESS,
  });

  try {
    console.log(`Checking status for session: ${sessionId}`);
    console.log();

    const status = await adapter.getTaskStatus(sessionId);

    console.log('✓ Status retrieved:');
    console.log(`  Session ID: ${status.sessionId}`);
    console.log(`  Status: ${status.status}`);
    console.log(`  Repository: ${status.repo}`);

    if (status.branch) {
      console.log(`  Branch: ${status.branch}`);
    }
    if (status.progress) {
      console.log(`  Progress: ${status.progress}`);
    }
    if (status.prUrl) {
      console.log(`  PR URL: ${status.prUrl}`);
    }
    if (status.error) {
      console.log(`  Error: ${status.error}`);
    }
  } catch (error) {
    console.error('✗ Failed to get status:', error);
  } finally {
    await adapter.cleanup();
  }
}

/**
 * Example 4: List all tasks
 */
async function exampleListTasks(): Promise<void> {
  console.log('\n=== Example 4: List All Tasks ===\n');

  const adapter = new CursorCloudAdapter({
    headless: HEADLESS,
  });

  try {
    const tasks = await adapter.listTasks();

    console.log(`✓ Found ${tasks.length} task(s):\n`);

    for (const task of tasks) {
      console.log(`  Session: ${task.sessionId}`);
      console.log(`    Repo: ${task.repo}`);
      console.log(`    Status: ${task.status}`);
      if (task.branch) {
        console.log(`    Branch: ${task.branch}`);
      }
      if (task.prUrl) {
        console.log(`    PR: ${task.prUrl}`);
      }
      if (task.submittedAt) {
        console.log(`    Submitted: ${task.submittedAt}`);
      }
      console.log();
    }
  } catch (error) {
    console.error('✗ Failed to list tasks:', error);
  } finally {
    await adapter.cleanup();
  }
}

/**
 * Example 5: Pull results from completed task
 */
async function examplePullResults(sessionId: string): Promise<void> {
  console.log('\n=== Example 5: Pull Results ===\n');

  const adapter = new CursorCloudAdapter({
    headless: HEADLESS,
  });

  try {
    console.log(`Pulling results for session: ${sessionId}`);
    console.log();

    const results = await adapter.pullResults(sessionId);

    console.log('✓ Results retrieved:');
    console.log(`  Session ID: ${results.sessionId}`);
    console.log(`  Repository: ${results.repo}`);

    if (results.branch) {
      console.log(`  Branch: ${results.branch}`);
    }
    if (results.prUrl) {
      console.log(`  PR URL: ${results.prUrl}`);
    }
    if (results.changes) {
      console.log(`  Changes: ${results.changes}`);
    }
    if (results.commits && results.commits.length > 0) {
      console.log('  Commits:');
      for (const commit of results.commits) {
        console.log(`    - ${commit}`);
      }
    }
    if (results.filesModified && results.filesModified.length > 0) {
      console.log('  Files modified:');
      for (const file of results.filesModified) {
        console.log(`    - ${file}`);
      }
    }
    if (results.completedAt) {
      console.log(`  Completed: ${results.completedAt}`);
    }
  } catch (error) {
    console.error('✗ Failed to pull results:', error);
  } finally {
    await adapter.cleanup();
  }
}

/**
 * Example 6: Monitor task until completion
 */
async function exampleMonitorTask(sessionId: string, maxWaitSeconds = 300): Promise<void> {
  console.log('\n=== Example 6: Monitor Task Until Completion ===\n');

  const adapter = new CursorCloudAdapter({
    headless: HEADLESS,
    reuseBrowserContext: true, // Reuse context for efficiency
  });

  try {
    console.log(`Monitoring session: ${sessionId}`);
    console.log(`Max wait time: ${maxWaitSeconds} seconds`);
    console.log();

    const startTime = Date.now();
    let lastStatus: TaskStatus | null = null;

    while (true) {
      // Check if timeout exceeded
      const elapsed = (Date.now() - startTime) / 1000;
      if (elapsed > maxWaitSeconds) {
        console.log(`⚠ Timeout reached (${maxWaitSeconds}s), stopping monitor`);
        break;
      }

      // Get current status
      const status = await adapter.getTaskStatus(sessionId);

      // Print status if changed
      if (status.status !== lastStatus) {
        console.log(`[${new Date().toLocaleTimeString()}] Status: ${status.status}`);
        if (status.progress) {
          console.log(`  Progress: ${status.progress}`);
        }
        lastStatus = status.status;
      }

      // Check if terminal state reached
      if (
        status.status === 'completed' ||
        status.status === 'failed' ||
        status.status === 'cancelled'
      ) {
        console.log();
        console.log(`✓ Task reached terminal state: ${status.status}`);

        if (status.prUrl) {
          console.log(`  PR URL: ${status.prUrl}`);
        }
        if (status.error) {
          console.log(`  Error: ${status.error}`);
        }

        break;
      }

      // Wait before next check
      await new Promise(resolve => setTimeout(resolve, 10000)); // 10 seconds
    }
  } catch (error) {
    console.error('✗ Monitoring failed:', error);
  } finally {
    await adapter.cleanup();
  }
}

// =============================================================================
// Main Function
// =============================================================================

async function main(): Promise<void> {
  console.log('Cursor Cloud Adapter - Usage Examples');
  console.log('='.repeat(60));

  // Parse command line arguments
  const args = process.argv.slice(2);
  const command = args[0] || 'all';

  try {
    switch (command) {
      case 'auth':
        await exampleCheckAuth();
        break;

      case 'submit': {
        const sessionId = await exampleSubmitTask();
        if (sessionId) {
          console.log(
            `\nTo check status: CURSOR_SESSION_ID=${sessionId} npx tsx ${process.argv[1]} status`,
          );
        }
        break;
      }

      case 'status': {
        const sessionId = process.env.CURSOR_SESSION_ID || args[1];
        if (!sessionId) {
          console.error('Error: Session ID required');
          console.error('Usage: CURSOR_SESSION_ID=<id> npx tsx example-cursor-usage.ts status');
          console.error('   Or: npx tsx example-cursor-usage.ts status <session-id>');
          process.exit(1);
        }
        await exampleGetStatus(sessionId);
        break;
      }

      case 'list':
        await exampleListTasks();
        break;

      case 'results': {
        const sessionId = process.env.CURSOR_SESSION_ID || args[1];
        if (!sessionId) {
          console.error('Error: Session ID required');
          console.error('Usage: CURSOR_SESSION_ID=<id> npx tsx example-cursor-usage.ts results');
          process.exit(1);
        }
        await examplePullResults(sessionId);
        break;
      }

      case 'monitor': {
        const sessionId = process.env.CURSOR_SESSION_ID || args[1];
        if (!sessionId) {
          console.error('Error: Session ID required');
          console.error('Usage: CURSOR_SESSION_ID=<id> npx tsx example-cursor-usage.ts monitor');
          process.exit(1);
        }
        await exampleMonitorTask(sessionId);
        break;
      }

      case 'all':
      default: {
        // Run all examples in sequence
        const isAuth = await exampleCheckAuth();

        if (!isAuth) {
          console.log('\n⚠ Not authenticated. Please authenticate first:');
          console.log('   HEADLESS=false npx tsx example-cursor-usage.ts auth');
          process.exit(1);
        }

        // Submit task
        const sessionId = await exampleSubmitTask();
        if (!sessionId) {
          console.log('\n✗ Failed to submit task, stopping examples');
          process.exit(1);
        }

        // Get status
        await exampleGetStatus(sessionId);

        // List tasks
        await exampleListTasks();

        // Note: We don't pull results or monitor by default since task may not be complete
        console.log('\n=== Additional Examples ===\n');
        console.log('To monitor task:');
        console.log(`  CURSOR_SESSION_ID=${sessionId} npx tsx ${process.argv[1]} monitor`);
        console.log();
        console.log('To pull results (when complete):');
        console.log(`  CURSOR_SESSION_ID=${sessionId} npx tsx ${process.argv[1]} results`);

        break;
      }
    }

    console.log('\n=== Examples Complete ===\n');
  } catch (error) {
    console.error('\nError running examples:', error);
    process.exit(1);
  }
}

// Run main function
if (import.meta.url === `file://${process.argv[1]}`) {
  main().catch(error => {
    console.error('Fatal error:', error);
    process.exit(1);
  });
}
