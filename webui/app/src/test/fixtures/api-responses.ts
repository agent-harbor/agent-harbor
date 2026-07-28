/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * API Response Fixture Factories
 *
 * These factories create fixture data using the exact API types from
 * @agent-harbor/rest-client. If the API types change (fields added,
 * removed, or renamed), these factories will fail at compile time,
 * serving as contract tests for API type alignment.
 */

import type {
  Session,
  CreateTaskResponse,
  TaskResponse,
  SessionStatus,
} from '@agent-harbor/rest-client';

/**
 * Creates a fixture Session matching the real API response shape.
 *
 * All required fields are populated with sensible defaults.
 * Use `overrides` to customize specific fields for test scenarios.
 */
export function createFixtureSession(overrides?: Partial<Session>): Session {
  return {
    id: 'session-fixture-1',
    status: 'running' as SessionStatus,
    createdAt: '2026-04-10T14:30:00Z',
    updatedAt: '2026-04-10T14:35:00Z',
    prompt: 'Implement OAuth2 authentication flow with refresh token support',
    vcs: {
      repo_url: 'https://github.com/acme/webapp.git',
      branch: 'main',
      commit: 'abc123def456',
    },
    runtime: {
      type: 'local',
    },
    agent: {
      type: 'claude-code',
      version: 'latest',
    },
    links: {
      self: '/api/v1/sessions/session-fixture-1',
      events: '/api/v1/sessions/session-fixture-1/events',
      logs: '/api/v1/sessions/session-fixture-1/logs',
    },
    ...overrides,
  };
}

/**
 * Creates a fixture CreateTaskResponse matching the real API response shape.
 */
export function createFixtureTaskResponse(
  overrides?: Partial<CreateTaskResponse>,
): CreateTaskResponse {
  return {
    task_id: 'task-fixture-1',
    session_ids: ['session-fixture-1'],
    status: 'running',
    links: {
      self: '/api/v1/tasks/task-fixture-1',
      events: '/api/v1/tasks/task-fixture-1/events',
      logs: '/api/v1/tasks/task-fixture-1/logs',
    },
    ...overrides,
  };
}

/**
 * Creates a fixture TaskResponse matching the real API response shape.
 */
export function createFixtureTaskDetail(overrides?: Partial<TaskResponse>): TaskResponse {
  return {
    id: 'task-fixture-1',
    prompt: 'Implement OAuth2 authentication flow',
    loop_type: 'single',
    loop_state: null,
    iteration: 0,
    status: 'running',
    session_count: 1,
    created_at: '2026-04-10T14:30:00Z',
    updated_at: '2026-04-10T14:35:00Z',
    links: {
      self: '/api/v1/tasks/task-fixture-1',
      sessions: '/api/v1/tasks/task-fixture-1/sessions',
      events: '/api/v1/tasks/task-fixture-1/events',
    },
    ...overrides,
  };
}
