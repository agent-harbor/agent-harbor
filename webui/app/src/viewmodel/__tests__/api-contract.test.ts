/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ViewModel API Contract Tests
 *
 * These tests verify that ViewModels correctly transform API response types
 * from @agent-harbor/rest-client into ViewProps. The fixture factories use
 * the exact API types, so if the API types change (fields added, removed,
 * or renamed), these tests will fail at compile time.
 *
 * This is NOT a duplication of the existing VM unit tests. Those tests verify
 * internal VM logic (truncation, formatting, etc.). These tests verify the
 * contract: "given a real API response shape, does the VM produce valid output?"
 */

import { describe, it, expect, vi } from 'vitest';
import {
  createFixtureSession,
  createFixtureTaskResponse,
  createFixtureTaskDetail,
} from '~/test/fixtures/api-responses';
import {
  SessionCardVM,
  truncatePrompt,
  formatSessionDate,
  shouldShowActivity,
  getRepoName,
  type SessionCardVMConfig,
} from '@agent-harbor/webui-shared/viewmodel/session-card-vm';
import type { Session, SessionStatus } from '@agent-harbor/rest-client';

// =============================================================================
// Helpers
// =============================================================================

/** Build a SessionCardVMConfig from an API Session fixture. */
function configFromSession(
  session: Session,
  overrides?: Partial<SessionCardVMConfig>,
): SessionCardVMConfig {
  return {
    session,
    isSelected: false,
    sessionStatus: session.status,
    activityLines: ['', '', ''],
    canStop: false,
    canCancel: false,
    onSelect: () => {},
    onStop: () => {},
    onCancel: () => {},
    ...overrides,
  };
}

// =============================================================================
// Contract Tests
// =============================================================================

describe('ViewModel API Contract Tests', () => {
  // ---------------------------------------------------------------------------
  // session-card-vm with Session API type
  // ---------------------------------------------------------------------------
  describe('session-card-vm with API Session type', () => {
    it('transforms a running session into valid view props', () => {
      const session = createFixtureSession({ status: 'running' });
      const vm = new SessionCardVM(configFromSession(session));

      expect(vm.sessionId).toBe(session.id);
      expect(vm.prompt).toBe(session.prompt);
      expect(vm.truncatedPrompt).toBeDefined();
      expect(vm.repoName).toBe('webapp');
      expect(vm.branch).toBe('main');
      expect(vm.agentType).toBe('claude-code');
      expect(vm.agentVersion).toBe('latest');
      expect(vm.showActivity).toBe(true);
      expect(vm.createdAtIso).toBe(session.createdAt);
      expect(vm.createdAtFormatted).toMatch(/^\d{2}\/\d{2}\/\d{4} \d{2}:\d{2}$/);
    });

    it('transforms a completed session correctly', () => {
      const session = createFixtureSession({ status: 'completed' });
      const vm = new SessionCardVM(configFromSession(session));

      expect(vm.showActivity).toBe(false);
      expect(vm.sessionStatus).toBe('completed');
    });

    it('transforms a failed session correctly', () => {
      const session = createFixtureSession({ status: 'failed' });
      const vm = new SessionCardVM(configFromSession(session));

      expect(vm.showActivity).toBe(false);
      expect(vm.sessionStatus).toBe('failed');
    });

    it('handles all SessionStatus values without error', () => {
      const allStatuses: SessionStatus[] = [
        'queued',
        'provisioning',
        'running',
        'pausing',
        'paused',
        'resuming',
        'stopping',
        'stopped',
        'completed',
        'failed',
        'cancelled',
      ];

      for (const status of allStatuses) {
        const session = createFixtureSession({ status });
        const vm = new SessionCardVM(configFromSession(session));
        // Should not throw; sessionStatus should pass through
        expect(vm.sessionStatus).toBe(status);
      }
    });

    it('produces a complete viewProps object from API Session', () => {
      const session = createFixtureSession();
      const onSelect = vi.fn();
      const onStop = vi.fn();
      const onCancel = vi.fn();
      const vm = new SessionCardVM(
        configFromSession(session, {
          isSelected: true,
          canStop: true,
          canCancel: true,
          changeSummary: '5 files (+100 -20)',
          onSelect,
          onStop,
          onCancel,
        }),
      );

      const props = vm.viewProps;

      // Verify all required ViewProps fields are populated
      expect(props.sessionId).toBe(session.id);
      expect(props.prompt).toBe(session.prompt);
      expect(props.truncatedPrompt).toBeDefined();
      expect(props.detailHref).toBe(`/tasks/${session.id}`);
      expect(props.sessionStatus).toBe('running');
      expect(props.repoName).toBe('webapp');
      expect(props.branch).toBe('main');
      expect(props.agentType).toBe('claude-code');
      expect(props.agentVersion).toBe('latest');
      expect(props.createdAtIso).toBe(session.createdAt);
      expect(props.createdAtFormatted).toBeDefined();
      expect(props.showActivity).toBe(true);
      expect(props.activityLines).toEqual(['', '', '']);
      expect(props.canStop).toBe(true);
      expect(props.canCancel).toBe(true);
      expect(props.changeSummary).toBe('5 files (+100 -20)');
      expect(props.isSelected).toBe(true);
      expect(props.onSelect).toBe(onSelect);
      expect(props.onStop).toBe(onStop);
      expect(props.onCancel).toBe(onCancel);
    });

    it('handles session with optional fields absent', () => {
      const session = createFixtureSession({
        vcs: {},
      });
      // Remove optional fields to simulate absent data from API

      const s = session as any;
      delete s.tenantId;
      delete s.projectId;
      delete s.delivery;
      delete s.labels;
      delete s.parentSessionIds;
      delete s.continuesFrom;
      delete s.recent_events;
      const vm = new SessionCardVM(configFromSession(session));

      expect(vm.repoName).toBe('Unknown');
      expect(vm.branch).toBeUndefined();
      // Should not throw
      expect(vm.viewProps).toBeDefined();
    });

    it('uses workspace mount path as repo label when VCS URL is absent', () => {
      const session = createFixtureSession({
        vcs: {},
        workspace: {
          snapshotProvider: 'in_place',
          mountPath: '/home/zahary/ah/security/agent-harbor',
        },
      });
      const vm = new SessionCardVM(configFromSession(session));

      expect(vm.repoName).toBe('agent-harbor');
      expect(vm.viewProps.repoName).toBe('agent-harbor');
    });

    it('handles session with DAG topology fields', () => {
      const session = createFixtureSession({
        parentSessionIds: ['parent-1', 'parent-2'],
        continuesFrom: 'compacted-session-1',
      });
      const vm = new SessionCardVM(configFromSession(session));

      // VM should still produce valid output; DAG fields are not consumed by card VM
      expect(vm.sessionId).toBe(session.id);
      expect(vm.viewProps).toBeDefined();
    });
  });

  // ---------------------------------------------------------------------------
  // Helper functions with API type fields
  // ---------------------------------------------------------------------------
  describe('helper functions with API Session fields', () => {
    it('truncatePrompt handles typical API prompt strings', () => {
      const session = createFixtureSession();
      const result = truncatePrompt(session.prompt);
      expect(result).toBeDefined();
      expect(result.length).toBeLessThanOrEqual(session.prompt.length + 3); // +3 for "..."
    });

    it('formatSessionDate handles API createdAt format', () => {
      const session = createFixtureSession();
      const result = formatSessionDate(session.createdAt);
      expect(result).toMatch(/^\d{2}\/\d{2}\/\d{4} \d{2}:\d{2}$/);
    });

    it('shouldShowActivity correctly classifies API SessionStatus values', () => {
      const activeStatuses: SessionStatus[] = [
        'running',
        'queued',
        'provisioning',
        'paused',
        'resuming',
        'stopping',
      ];
      const terminalStatuses: SessionStatus[] = ['completed', 'failed', 'cancelled', 'stopped'];

      for (const s of activeStatuses) {
        expect(shouldShowActivity(s)).toBe(true);
      }
      for (const s of terminalStatuses) {
        expect(shouldShowActivity(s)).toBe(false);
      }
    });

    it('getRepoName extracts name from API vcs.repo_url', () => {
      const session = createFixtureSession();
      expect(getRepoName(session.vcs.repo_url)).toBe('webapp');
    });

    it('getRepoName falls back to API workspace.mountPath', () => {
      const session = createFixtureSession({
        vcs: {},
        workspace: {
          snapshotProvider: 'in_place',
          mountPath: '/tmp/agent-harbor',
        },
      });
      expect(getRepoName(session.vcs.repo_url, session.workspace?.mountPath)).toBe('agent-harbor');
    });
  });

  // ---------------------------------------------------------------------------
  // CreateTaskResponse fixture compile-time contract
  // ---------------------------------------------------------------------------
  describe('CreateTaskResponse fixture', () => {
    it('has required fields populated', () => {
      const response = createFixtureTaskResponse();
      expect(response.task_id).toBe('task-fixture-1');
      expect(response.session_ids).toEqual(['session-fixture-1']);
      expect(response.status).toBe('running');
      expect(response.links.self).toBeDefined();
      expect(response.links.events).toBeDefined();
      expect(response.links.logs).toBeDefined();
    });

    it('supports optional phase and executive_summary fields', () => {
      const response = createFixtureTaskResponse({
        phase: 'implementation',
        executive_summary: 'Working on OAuth2 flow',
        elapsed_ms: 12345,
      });
      expect(response.phase).toBe('implementation');
      expect(response.executive_summary).toBe('Working on OAuth2 flow');
      expect(response.elapsed_ms).toBe(12345);
    });
  });

  // ---------------------------------------------------------------------------
  // TaskResponse fixture compile-time contract
  // ---------------------------------------------------------------------------
  describe('TaskResponse fixture', () => {
    it('has required fields populated', () => {
      const task = createFixtureTaskDetail();
      expect(task.id).toBe('task-fixture-1');
      expect(task.prompt).toBeDefined();
      expect(task.status).toBe('running');
      expect(task.session_count).toBe(1);
      expect(task.created_at).toBeDefined();
      expect(task.updated_at).toBeDefined();
      expect(task.links.self).toBeDefined();
      expect(task.links.sessions).toBeDefined();
      expect(task.links.events).toBeDefined();
    });

    it('supports optional fields', () => {
      const task = createFixtureTaskDetail({
        workspace_path: '/tmp/workspace',
        phase: 'review',
        executive_summary: 'Code review in progress',
        elapsed_ms: 60000,
      });
      expect(task.workspace_path).toBe('/tmp/workspace');
      expect(task.phase).toBe('review');
      expect(task.executive_summary).toBe('Code review in progress');
      expect(task.elapsed_ms).toBe(60000);
    });
  });
});
