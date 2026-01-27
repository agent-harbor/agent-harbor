/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Global setup for Playwright E2E tests
 * Pre-populates the mock server with test sessions so they're available for all tests
 */

async function globalSetup() {
  const API_BASE_URL = process.env.API_BASE_URL || 'http://localhost:3001';

  console.log('[Global Setup] Creating test sessions...');

  try {
    // Create test session 1: Running with activity
    const session1 = await fetch(`${API_BASE_URL}/api/v1/sessions`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        prompt: 'Implement user authentication feature',
        agents: [
          {
            type: 'opencode-local',
            version: 'latest',
            count: 1,
          },
        ],
        repo: {
          url: 'https://github.com/test/repo',
          branch: 'feature/auth',
        },
      }),
    });

    if (!session1.ok) {
      console.warn(`[Global Setup] Failed to create session 1: ${session1.statusText}`);
    } else {
      const data = await session1.json();
      console.log(`[Global Setup] Created session: ${data.sessionIds?.[0] || 'unknown'}`);
    }

    // Create test session 2: Completed
    const session2 = await fetch(`${API_BASE_URL}/api/v1/sessions`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        prompt: 'Fix bug in checkout flow',
        agents: [
          {
            type: 'opencode-local',
            version: 'latest',
            count: 1,
          },
        ],
        repo: {
          url: 'https://github.com/test/repo',
          branch: 'bugfix/checkout',
        },
      }),
    });

    if (!session2.ok) {
      console.warn(`[Global Setup] Failed to create session 2: ${session2.statusText}`);
    } else {
      const data = await session2.json();
      console.log(`[Global Setup] Created session: ${data.sessionIds?.[0] || 'unknown'}`);
    }

    // Create test session 3: Running with different activity
    const session3 = await fetch(`${API_BASE_URL}/api/v1/sessions`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        prompt: 'Optimize database queries',
        agents: [
          {
            type: 'opencode-local',
            version: 'latest',
            count: 1,
          },
        ],
        repo: {
          url: 'https://github.com/test/repo',
          branch: 'perf/database',
        },
      }),
    });

    if (!session3.ok) {
      console.warn(`[Global Setup] Failed to create session 3: ${session3.statusText}`);
    } else {
      const data = await session3.json();
      console.log(`[Global Setup] Created session: ${data.sessionIds?.[0] || 'unknown'}`);
    }

    // Create test session 4: Paused
    const session4 = await fetch(`${API_BASE_URL}/api/v1/sessions`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        prompt: 'Refactor API endpoints',
        agents: [
          {
            type: 'opencode-local',
            version: 'latest',
            count: 1,
          },
        ],
        repo: {
          url: 'https://github.com/test/repo',
          branch: 'refactor/api',
        },
      }),
    });

    if (!session4.ok) {
      console.warn(`[Global Setup] Failed to create session 4: ${session4.statusText}`);
    } else {
      const data = await session4.json();
      console.log(`[Global Setup] Created session: ${data.sessionIds?.[0] || 'unknown'}`);
    }

    // Create test session 5: Running with file operations
    const session5 = await fetch(`${API_BASE_URL}/api/v1/sessions`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        prompt: 'Add dark mode theme',
        agents: [
          {
            type: 'opencode-local',
            version: 'latest',
            count: 1,
          },
        ],
        repo: {
          url: 'https://github.com/test/repo',
          branch: 'feature/dark-mode',
        },
      }),
    });

    if (!session5.ok) {
      console.warn(`[Global Setup] Failed to create session 5: ${session5.statusText}`);
    } else {
      const data = await session5.json();
      console.log(`[Global Setup] Created session: ${data.sessionIds?.[0] || 'unknown'}`);
    }

    // Give the mock server a moment to process scenarios
    await new Promise(resolve => setTimeout(resolve, 2000));

    console.log('[Global Setup] Test sessions created successfully');
  } catch (error) {
    console.error('[Global Setup] Error creating test sessions:', error);
    // Don't fail setup - tests can still run with empty state
  }
}

export default globalSetup;
