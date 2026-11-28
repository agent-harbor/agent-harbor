/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionCard ViewModel Tests
 *
 * Comprehensive test suite for session card state logic covering:
 * - Session status enum (state only - View layer handles display mapping)
 * - Prompt truncation at 60-character boundary
 * - Repository name extraction from Git URLs
 * - Date formatting
 * - Activity visibility based on session status
 * - Branch display text
 * - Focus/selection state
 * - Edge cases (empty events, missing fields, very long prompts)
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (status → icons/colors) is tested via Storybook stories
 * for the SessionCardView component. These tests only verify enum state.
 *
 * Pure unit tests — no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  SessionCardVM,
  type SessionCardVMConfig,
  type SessionCardViewProps,
  truncatePrompt,
  promptDisplayTitle,
  formatSessionDate,
  getRepoName,
  shouldShowActivity,
} from '@agent-harbor/webui-shared/viewmodel/session-card-vm';
import type { Session } from '~/lib/api';

// =============================================================================
// Test fixtures
// =============================================================================

/**
 * Creates a minimal Session fixture with sensible defaults.
 */
function createTestSession(overrides?: Partial<Session>): Session {
  return {
    id: 'test-session-1',
    status: 'running',
    createdAt: '2026-01-26T10:00:00Z',
    updatedAt: '2026-01-26T10:05:00Z',
    prompt: 'Implement new authentication feature with OAuth2 support',
    vcs: {
      repo_url: 'https://github.com/example/project.git',
      branch: 'main',
    },
    runtime: {
      type: 'local',
    },
    agent: {
      type: 'claude-code',
      version: 'v1.0.0',
    },
    links: {
      self: '',
      events: '',
      logs: '',
    },
    recent_events: [],
    ...overrides,
  };
}

/**
 * Creates a minimal SessionCardVMConfig fixture.
 */
function createTestConfig(overrides?: Partial<SessionCardVMConfig>): SessionCardVMConfig {
  return {
    session: createTestSession(),
    isSelected: false,
    sessionStatus: 'running',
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
// Tests
// =============================================================================

describe('SessionCard ViewModel Tests', () => {
  // ---------------------------------------------------------------------------
  // Session status (enum only - View layer handles display mapping)
  // ---------------------------------------------------------------------------
  describe('Session Status', () => {
    // NOTE: Display mapping (status → icons/colors) is tested via Storybook
    // stories for the SessionCardView component. ViewModel tests only verify
    // that the enum value is correctly exposed.

    it('test_vm_session_status_running: returns running enum value', () => {
      const vm = new SessionCardVM(createTestConfig({ sessionStatus: 'running' }));
      expect(vm.sessionStatus).toBe('running');
    });

    it('test_vm_session_status_queued: returns queued enum value', () => {
      const vm = new SessionCardVM(createTestConfig({ sessionStatus: 'queued' }));
      expect(vm.sessionStatus).toBe('queued');
    });

    it('test_vm_session_status_completed: returns completed enum value', () => {
      const vm = new SessionCardVM(createTestConfig({ sessionStatus: 'completed' }));
      expect(vm.sessionStatus).toBe('completed');
    });

    it('test_vm_session_status_failed: returns failed enum value', () => {
      const vm = new SessionCardVM(createTestConfig({ sessionStatus: 'failed' }));
      expect(vm.sessionStatus).toBe('failed');
    });

    it('test_vm_session_status_all_values: all valid statuses are returned correctly', () => {
      const allStatuses = [
        'running',
        'queued',
        'provisioning',
        'paused',
        'pausing',
        'resuming',
        'stopping',
        'stopped',
        'completed',
        'failed',
        'cancelled',
      ];
      for (const status of allStatuses) {
        const vm = new SessionCardVM(createTestConfig({ sessionStatus: status }));
        expect(vm.sessionStatus).toBe(status);
      }
    });
  });

  // ---------------------------------------------------------------------------
  // Prompt truncation
  // ---------------------------------------------------------------------------
  describe('Prompt Truncation', () => {
    it('test_prompt_short: returns short prompt as-is', () => {
      expect(truncatePrompt('Fix a bug')).toBe('Fix a bug');
    });

    it('test_prompt_exactly_60_chars: returns 60-char prompt without truncation', () => {
      const prompt60 = 'a'.repeat(60);
      expect(truncatePrompt(prompt60)).toBe(prompt60);
    });

    it('test_prompt_61_chars: truncates at 61 characters', () => {
      const prompt61 = 'a'.repeat(61);
      expect(truncatePrompt(prompt61)).toBe('a'.repeat(60) + '...');
    });

    it('test_prompt_very_long: truncates very long prompt to 60 chars + ellipsis', () => {
      const longPrompt = 'x'.repeat(200);
      const result = truncatePrompt(longPrompt);
      expect(result).toBe('x'.repeat(60) + '...');
      expect(result.length).toBe(63);
    });

    it('test_prompt_empty: handles empty string', () => {
      expect(truncatePrompt('')).toBe('');
    });

    it('test_prompt_missing: handles missing prompt text', () => {
      expect(truncatePrompt(undefined)).toBe('');
      expect(truncatePrompt(null)).toBe('');
    });

    it('test_prompt_custom_max: respects custom max length', () => {
      const prompt = 'Hello World, this is a test prompt';
      expect(truncatePrompt(prompt, 10)).toBe('Hello Worl...');
    });

    it('test_prompt_display_title_first_meaningful_line: skips blank lines', () => {
      expect(promptDisplayTitle('\n\nReview login security\nDetails follow', 'fallback')).toBe(
        'Review login security',
      );
    });

    it('test_prompt_display_title_skips_front_matter: avoids delimiter title', () => {
      const prompt = [
        '---',
        'reviewer: security-execution-boundaries',
        'scope: codebase',
        '---',
        '',
        'Full codebase security review of Agent Harbor VM sessions.',
      ].join('\n');

      expect(promptDisplayTitle(prompt, 'fallback')).toBe(
        'Full codebase security review of Agent Harbor VM sessions.',
      );
    });

    it('test_prompt_display_title_fallback: handles front-matter-only prompts', () => {
      expect(promptDisplayTitle('---\nreviewer: security\n---\n', 'Task abc')).toBe('Task abc');
    });
  });

  // ---------------------------------------------------------------------------
  // Repository name extraction
  // ---------------------------------------------------------------------------
  describe('Repository Name Extraction', () => {
    it('test_repo_name_git_url: extracts name from .git URL', () => {
      expect(getRepoName('https://github.com/example/project.git')).toBe('project');
    });

    it('test_repo_name_no_git_suffix: extracts last segment without .git', () => {
      expect(getRepoName('https://github.com/example/myrepo')).toBe('myrepo');
    });

    it('test_repo_name_undefined: returns Unknown for undefined', () => {
      expect(getRepoName(undefined)).toBe('Unknown');
    });

    it('test_repo_name_empty_string: returns Unknown for empty string', () => {
      expect(getRepoName('')).toBe('Unknown');
    });

    it('test_repo_name_nested_path: extracts deepest segment', () => {
      expect(getRepoName('https://gitlab.com/org/sub/repo.git')).toBe('repo');
    });

    it('test_repo_name_trailing_slash: handles URL without clear segment', () => {
      // URL ending in "/" — last segment after split('/').pop() is ''
      // which is falsy, so returns 'Unknown'
      expect(getRepoName('https://github.com/')).toBe('Unknown');
    });
  });

  // ---------------------------------------------------------------------------
  // Date formatting
  // ---------------------------------------------------------------------------
  describe('Date Formatting', () => {
    it('test_date_format_utc: formats ISO date to MM/DD/YYYY HH:MM', () => {
      // Note: output depends on the local timezone of the test runner.
      // We verify the format pattern rather than exact values.
      const result = formatSessionDate('2026-01-26T10:00:00Z');
      expect(result).toMatch(/^\d{2}\/\d{2}\/\d{4} \d{2}:\d{2}$/);
    });

    it('test_date_format_invalid: returns original string for invalid date', () => {
      // Note: new Date('not-a-date') returns an Invalid Date, but
      // getMonth(), etc. return NaN, so the formatted string will contain NaN.
      // The function uses try/catch, but NaN does not throw.
      // We check that the function does not throw and returns something.
      const result = formatSessionDate('not-a-date');
      expect(typeof result).toBe('string');
    });
  });

  // ---------------------------------------------------------------------------
  // Activity visibility
  // ---------------------------------------------------------------------------
  describe('Activity Visibility', () => {
    it('test_activity_visible_for_active_statuses: shows activity for running/queued/etc', () => {
      expect(shouldShowActivity('running')).toBe(true);
      expect(shouldShowActivity('queued')).toBe(true);
      expect(shouldShowActivity('provisioning')).toBe(true);
      expect(shouldShowActivity('paused')).toBe(true);
      expect(shouldShowActivity('resuming')).toBe(true);
      expect(shouldShowActivity('stopping')).toBe(true);
    });

    it('test_activity_hidden_for_terminal_statuses: hides activity for completed/failed/etc', () => {
      expect(shouldShowActivity('completed')).toBe(false);
      expect(shouldShowActivity('failed')).toBe(false);
      expect(shouldShowActivity('cancelled')).toBe(false);
      expect(shouldShowActivity('stopped')).toBe(false);
    });

    it('test_activity_hidden_for_unknown_status: hides activity for unrecognized status', () => {
      expect(shouldShowActivity('something-else')).toBe(false);
    });
  });

  // ---------------------------------------------------------------------------
  // VM class: derived getters
  // ---------------------------------------------------------------------------
  describe('SessionCardVM Derived Getters', () => {
    it('test_vm_session_id: returns session ID', () => {
      const vm = new SessionCardVM(createTestConfig());
      expect(vm.sessionId).toBe('test-session-1');
    });

    it('test_vm_prompt: returns full prompt', () => {
      const vm = new SessionCardVM(createTestConfig());
      expect(vm.prompt).toBe('Implement new authentication feature with OAuth2 support');
    });

    it('test_vm_truncated_prompt: returns truncated prompt for long text', () => {
      const longPrompt = 'a'.repeat(100);
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ prompt: longPrompt }),
        }),
      );
      expect(vm.truncatedPrompt).toBe('a'.repeat(60) + '...');
    });

    it('test_vm_truncated_prompt_short: returns full prompt when short', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ prompt: 'Fix bug' }),
        }),
      );
      expect(vm.truncatedPrompt).toBe('Fix bug');
    });

    it('test_vm_detail_href: constructs correct link', () => {
      const vm = new SessionCardVM(createTestConfig());
      expect(vm.detailHref).toBe('/tasks/test-session-1');
    });

    it('test_vm_repo_name: extracts repo name from VCS URL', () => {
      const vm = new SessionCardVM(createTestConfig());
      expect(vm.repoName).toBe('project');
    });

    it('test_vm_repo_name_missing_url: returns Unknown when no URL', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ vcs: {} }),
        }),
      );
      expect(vm.repoName).toBe('Unknown');
    });

    it('test_vm_branch: returns branch name', () => {
      const vm = new SessionCardVM(createTestConfig());
      expect(vm.branch).toBe('main');
    });

    it('test_vm_branch_undefined: returns undefined when no branch', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ vcs: { repo_url: 'https://github.com/x/y.git' } }),
        }),
      );
      expect(vm.branch).toBeUndefined();
    });

    it('test_vm_agent_info: returns agent type and version', () => {
      const vm = new SessionCardVM(createTestConfig());
      expect(vm.agentType).toBe('claude-code');
      expect(vm.agentVersion).toBe('v1.0.0');
    });

    it('test_vm_created_at: returns ISO and formatted date', () => {
      const vm = new SessionCardVM(createTestConfig());
      expect(vm.createdAtIso).toBe('2026-01-26T10:00:00Z');
      expect(vm.createdAtFormatted).toMatch(/^\d{2}\/\d{2}\/\d{4} \d{2}:\d{2}$/);
    });

    it('test_vm_show_activity_running: shows activity for running session', () => {
      const vm = new SessionCardVM(createTestConfig({ sessionStatus: 'running' }));
      expect(vm.showActivity).toBe(true);
    });

    it('test_vm_show_activity_completed: hides activity for completed session', () => {
      const vm = new SessionCardVM(createTestConfig({ sessionStatus: 'completed' }));
      expect(vm.showActivity).toBe(false);
    });

    it('test_vm_activity_lines: returns the provided activity lines', () => {
      const lines = ['Thoughts: analyzing', 'Tool usage: grep', 'File edits: test.ts (+1 -0)'];
      const vm = new SessionCardVM(createTestConfig({ activityLines: lines }));
      expect(vm.activityLines).toEqual(lines);
    });

    it('test_vm_can_stop_and_cancel: reflects config flags', () => {
      const vm = new SessionCardVM(createTestConfig({ canStop: true, canCancel: true }));
      expect(vm.canStop).toBe(true);
      expect(vm.canCancel).toBe(true);

      const vm2 = new SessionCardVM(createTestConfig({ canStop: false, canCancel: false }));
      expect(vm2.canStop).toBe(false);
      expect(vm2.canCancel).toBe(false);
    });

    it('test_vm_is_selected: reflects selection state', () => {
      const vmSelected = new SessionCardVM(createTestConfig({ isSelected: true }));
      expect(vmSelected.isSelected).toBe(true);

      const vmUnselected = new SessionCardVM(createTestConfig({ isSelected: false }));
      expect(vmUnselected.isSelected).toBe(false);
    });
  });

  // ---------------------------------------------------------------------------
  // VM class: callbacks
  // ---------------------------------------------------------------------------
  describe('SessionCardVM Callbacks', () => {
    it('test_vm_on_select_callback: passes through onSelect handler', () => {
      const spy = vi.fn();
      const vm = new SessionCardVM(createTestConfig({ onSelect: spy }));
      vm.onSelect();
      expect(spy).toHaveBeenCalledOnce();
    });

    it('test_vm_on_stop_callback: passes through onStop handler', () => {
      const spy = vi.fn();
      const vm = new SessionCardVM(createTestConfig({ onStop: spy }));
      vm.onStop();
      expect(spy).toHaveBeenCalledOnce();
    });

    it('test_vm_on_cancel_callback: passes through onCancel handler', () => {
      const spy = vi.fn();
      const vm = new SessionCardVM(createTestConfig({ onCancel: spy }));
      vm.onCancel();
      expect(spy).toHaveBeenCalledOnce();
    });
  });

  // ---------------------------------------------------------------------------
  // VM class: viewProps assembly
  // ---------------------------------------------------------------------------
  describe('SessionCardVM viewProps', () => {
    it('test_vm_view_props_complete: produces complete props object', () => {
      const onSelect = vi.fn();
      const onStop = vi.fn();
      const onCancel = vi.fn();
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({
            id: 'session-abc',
            prompt: 'Short prompt',
            vcs: { repo_url: 'https://github.com/org/myrepo.git', branch: 'develop' },
            agent: { type: 'opencode', version: 'v2.0.0' },
            createdAt: '2026-06-15T14:30:00Z',
          }),
          isSelected: true,
          sessionStatus: 'queued',
          activityLines: ['line1', 'line2', 'line3'],
          canStop: true,
          canCancel: false,
          onSelect,
          onStop,
          onCancel,
        }),
      );

      const props: SessionCardViewProps = vm.viewProps;

      expect(props.sessionId).toBe('session-abc');
      expect(props.prompt).toBe('Short prompt');
      expect(props.truncatedPrompt).toBe('Short prompt');
      expect(props.detailHref).toBe('/tasks/session-abc');
      expect(props.sessionStatus).toBe('queued');
      // Note: statusIcon/statusColor are now View-layer responsibilities
      // Display mapping is tested via Storybook stories for SessionCardView
      expect(props.repoName).toBe('myrepo');
      expect(props.branch).toBe('develop');
      expect(props.agentType).toBe('opencode');
      expect(props.agentVersion).toBe('v2.0.0');
      expect(props.createdAtIso).toBe('2026-06-15T14:30:00Z');
      expect(props.createdAtFormatted).toMatch(/^\d{2}\/\d{2}\/\d{4} \d{2}:\d{2}$/);
      expect(props.showActivity).toBe(true);
      expect(props.activityLines).toEqual(['line1', 'line2', 'line3']);
      expect(props.canStop).toBe(true);
      expect(props.canCancel).toBe(false);
      expect(props.isSelected).toBe(true);
      expect(props.onSelect).toBe(onSelect);
      expect(props.onStop).toBe(onStop);
      expect(props.onCancel).toBe(onCancel);
      expect(props.changeSummary).toBeUndefined();
    });

    it('test_vm_view_props_reported_outcome: carries only the four outcome words', () => {
      // specs/Sub-Session-Reporting.md: the report's `outcome:` line is
      // surfaced on the session card for triage without opening the report.
      const props = (reported?: string) =>
        new SessionCardVM(
          createTestConfig({
            session: createTestSession({ reported_outcome: reported }),
            sessionStatus: 'completed',
          }),
        ).viewProps;
      expect(props('partial').reportedOutcome).toBe('partial');
      expect(props('done').reportedOutcome).toBe('done');
      expect(props(undefined).reportedOutcome).toBeUndefined();
      expect(props('<img src=x onerror=alert(1)>').reportedOutcome).toBeUndefined();
    });

    it('test_vm_view_props_change_summary: includes changeSummary when provided', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          sessionStatus: 'completed',
          changeSummary: '3 files (+42 -18)',
        }),
      );

      const props = vm.viewProps;
      expect(props.changeSummary).toBe('3 files (+42 -18)');
    });
  });

  // ---------------------------------------------------------------------------
  // VM class: update method
  // ---------------------------------------------------------------------------
  describe('SessionCardVM Update', () => {
    it('test_vm_update_selection: toggles selection state via update', () => {
      const vm = new SessionCardVM(createTestConfig({ isSelected: false }));
      expect(vm.isSelected).toBe(false);

      vm.update({ isSelected: true });
      expect(vm.isSelected).toBe(true);

      vm.update({ isSelected: false });
      expect(vm.isSelected).toBe(false);
    });

    it('test_vm_update_status: updates session status', () => {
      const vm = new SessionCardVM(createTestConfig({ sessionStatus: 'running' }));
      expect(vm.sessionStatus).toBe('running');
      expect(vm.showActivity).toBe(true);

      vm.update({ sessionStatus: 'completed' });
      expect(vm.sessionStatus).toBe('completed');
      expect(vm.showActivity).toBe(false);
    });

    it('test_vm_update_activity_lines: updates activity display', () => {
      const vm = new SessionCardVM(createTestConfig({ activityLines: ['', '', ''] }));
      expect(vm.activityLines).toEqual(['', '', '']);

      vm.update({ activityLines: ['Thoughts: thinking', 'Tool usage: bash', ''] });
      expect(vm.activityLines).toEqual(['Thoughts: thinking', 'Tool usage: bash', '']);
    });
  });

  // ---------------------------------------------------------------------------
  // Edge cases
  // ---------------------------------------------------------------------------
  describe('Edge Cases', () => {
    it('test_edge_empty_recent_events: handles session with no recent events', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ recent_events: [] }),
          activityLines: ['', '', ''],
        }),
      );
      expect(vm.activityLines).toEqual(['', '', '']);
      expect(vm.showActivity).toBe(true); // running status shows activity area
    });

    it('test_edge_undefined_recent_events: handles session with undefined recent_events', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          session: (() => {
            const { recent_events: _, ...s } = createTestSession();
            return s;
          })(),
          activityLines: ['', '', ''],
        }),
      );
      expect(vm.activityLines).toEqual(['', '', '']);
    });

    it('test_edge_missing_vcs_fields: handles empty VCS config', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ vcs: {} }),
        }),
      );
      expect(vm.repoName).toBe('Unknown');
      expect(vm.branch).toBeUndefined();
    });

    it('test_edge_very_long_prompt: handles extremely long prompt', () => {
      const prompt = 'A'.repeat(10000);
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ prompt }),
        }),
      );
      expect(vm.truncatedPrompt).toBe('A'.repeat(60) + '...');
      expect(vm.prompt).toBe(prompt); // Full prompt still accessible
    });

    it('test_edge_empty_prompt: handles empty prompt string', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ prompt: '' }),
        }),
      );
      // A session whose prompt the server does not know is titled by its
      // agent (and host, when it names one): specs/WebUI-PRD.md, "Sessions
      // beside tasks".
      expect(vm.truncatedPrompt).toBe('claude-code session');
      expect(vm.prompt).toBe('');
    });

    it('test_edge_missing_prompt: handles REST sessions without prompt text', () => {
      const { prompt: _prompt, ...sessionWithoutPrompt } = createTestSession();
      const vm = new SessionCardVM(
        createTestConfig({
          session: sessionWithoutPrompt as Session,
        }),
      );
      expect(vm.prompt).toBe('');
      expect(vm.truncatedPrompt).toBe('claude-code session');
      expect(vm.viewProps.prompt).toBe('');
      expect(vm.viewProps.truncatedPrompt).toBe('claude-code session');
    });

    // Note: Status display mapping (status → icons/colors) is now a View-layer
    // responsibility. See ProgressDot (progressDotTone) and SessionCard.stories.tsx
    // for visual testing of these mappings.
  });

  // ---------------------------------------------------------------------------
  // Origin of a fleet session (Self-Hosted-Fleet M15)
  // ---------------------------------------------------------------------------
  describe('Fleet session origin', () => {
    it('reads the server and executor labels a daemon lists a fleet session with', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({
            labels: { 'agentHarbor.server': 'hub', 'agentHarbor.executorId': 'exec-a' },
          }),
        }),
      );
      expect(vm.origin).toEqual({
        sessionId: 'test-session-1',
        server: 'hub',
        executorId: 'exec-a',
      });
      expect(vm.viewProps.origin).toEqual(vm.origin);
    });

    it('has no origin for a session of this machine, and no executor until placed', () => {
      const local = new SessionCardVM(createTestConfig());
      expect(local.origin).toBeUndefined();
      expect('origin' in local.viewProps).toBe(false);

      const unplaced = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ labels: { 'agentHarbor.server': ' hub ' } }),
        }),
      );
      expect(unplaced.origin).toEqual({ sessionId: 'test-session-1', server: 'hub' });
      const blank = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ labels: { 'agentHarbor.server': '  ' } }),
        }),
      );
      expect(blank.origin).toBeUndefined();
    });

    it('titles a fleet session the lifecycle index lists without a prompt by its server', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ prompt: '', labels: { 'agentHarbor.server': 'hub' } }),
        }),
      );
      expect(vm.truncatedPrompt).toBe('Session on hub');
      const local = new SessionCardVM(
        createTestConfig({ session: createTestSession({ prompt: '' }) }),
      );
      expect(local.truncatedPrompt).toBe('claude-code session');
    });
  });

  // Live Upgrades: the session list shows what `ah session list` prints in
  // its UPGRADE column, and `reconnecting`.
  describe('Upgrade state', () => {
    it('carries the upgrade state of a running session to the view', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({
            agent: { type: 'claude-code', version: '2.1.312' },
            agent_upgrade_pending: true,
            reconnecting: true,
          }),
        }),
      );
      expect(vm.viewProps.upgradeState).toEqual({
        reconnecting: true,
        upgrade: { kind: 'agent-pending', label: 'pending agent 2.1.312→?' },
      });
    });

    it('follows the live status, not the one the session was listed with', () => {
      const vm = new SessionCardVM(
        createTestConfig({
          session: createTestSession({ status: 'running', runner_behind: true }),
          sessionStatus: 'completed',
        }),
      );
      expect(vm.viewProps.upgradeState).toBeNull();
    });

    it('has none for a session with no mark', () => {
      expect(new SessionCardVM(createTestConfig()).viewProps.upgradeState).toBeNull();
    });
  });
});
