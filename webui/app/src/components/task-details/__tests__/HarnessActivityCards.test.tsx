/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for HarnessActivityCards: SubAgent, Delegation, and Orchestration cards.
 *
 * Uses Vitest + @solidjs/testing-library following the same patterns as
 * the existing ActivityCard and ThoughtCard test suites.
 */

import { describe, it, expect, afterEach } from 'vitest';
import { render, screen, cleanup } from '@solidjs/testing-library';

import {
  SubAgentActivityCard,
  DelegationActivityCard,
  OrchestrationActivityCard,
} from '@agent-harbor/webui-shared/components/task-details/HarnessActivityCards';

// =============================================================================
// SubAgentActivityCard
// =============================================================================

describe('SubAgentActivityCard', () => {
  afterEach(() => {
    cleanup();
  });

  it('renders sub-agent identity and latest activity', () => {
    render(() => (
      <SubAgentActivityCard
        subAgentId="sess-child-1"
        parentSessionId="sess-parent-0"
        latestActivity="running tests"
        timestamp="10:30:00"
      />
    ));

    // The header names the sub-agent; the body says its status once.
    expect(screen.getByTestId('card-title').textContent).toBe('sess-child-1');
    expect(screen.getByTestId('sub-agent-card').textContent).toContain('Starting');
  });

  it('does not repeat a status-only activity line', () => {
    render(() => (
      <SubAgentActivityCard
        subAgentId="sess-child-9"
        parentSessionId="sess-parent-0"
        latestActivity="Status: completed"
        status="completed"
        timestamp="10:30:00"
      />
    ));

    const card = screen.getByTestId('sub-agent-card');
    expect(card.textContent).toContain('Completed');
    expect(card.textContent).not.toContain('Status: completed');
  });

  it('shows latest activity summary', () => {
    render(() => (
      <SubAgentActivityCard
        subAgentId="sess-child-2"
        parentSessionId="sess-parent-0"
        latestActivity="running tests"
        timestamp="10:31:00"
      />
    ));

    const card = screen.getByTestId('sub-agent-card');
    expect(card.textContent).toContain('running tests');
  });

  it('shows event count when provided', () => {
    render(() => (
      <SubAgentActivityCard
        subAgentId="sess-child-3"
        parentSessionId="sess-parent-abc"
        latestActivity="analyzing code"
        eventCount={5}
        timestamp="10:32:00"
      />
    ));

    const card = screen.getByTestId('sub-agent-card');
    expect(card.textContent).toContain('5 events');
  });

  it('renders with correct card type attribute', () => {
    render(() => (
      <SubAgentActivityCard
        subAgentId="sess-child-4"
        parentSessionId="sess-parent-0"
        latestActivity="modified README"
        timestamp="10:33:00"
      />
    ));

    const card = screen.getByTestId('activity-card');
    expect(card.getAttribute('data-card-type')).toBe('sub-agent');
  });

  it('applies dimmed styling when isDimmed is true', () => {
    render(() => (
      <SubAgentActivityCard
        subAgentId="sess-child-5"
        parentSessionId="sess-parent-0"
        latestActivity="summary"
        timestamp="10:34:00"
        isDimmed={true}
      />
    ));

    const card = screen.getByTestId('activity-card');
    // FEED-40: dimmed by its text colour and faded fills, never by an opacity on the card.
    expect(card.hasAttribute('data-dimmed')).toBe(true);
    expect(card.className).not.toMatch(/(^|\s)opacity-/);
  });

  it('renders timestamp', () => {
    render(() => (
      <SubAgentActivityCard
        subAgentId="sess-child-6"
        parentSessionId="sess-parent-0"
        latestActivity="summary"
        timestamp="14:05:22"
      />
    ));

    const timestamp = screen.getByTestId('card-timestamp');
    expect(timestamp.textContent).toBe('14:05:22');
  });

  it('renders status dot for running status', () => {
    render(() => (
      <SubAgentActivityCard
        subAgentId="sess-child-7"
        parentSessionId="sess-parent-0"
        latestActivity="working"
        status="running"
        timestamp="10:35:00"
      />
    ));

    const card = screen.getByTestId('sub-agent-card');
    // Should have a green status dot
    const statusDot = card.querySelector('[aria-label="Status: running"]');
    expect(statusDot).toBeTruthy();
  });
});

// =============================================================================
// DelegationActivityCard
// =============================================================================

describe('DelegationActivityCard', () => {
  afterEach(() => {
    cleanup();
  });

  it('shows agent counts', () => {
    render(() => (
      <DelegationActivityCard
        kind="step"
        description="Processing batch"
        activeSubAgents={2}
        totalSubAgents={3}
        timestamp="11:00:00"
      />
    ));

    const card = screen.getByTestId('delegation-card');
    expect(card).toBeTruthy();
    expect(card.textContent).toContain('2/3');
  });

  it('renders delegation kind', () => {
    render(() => (
      <DelegationActivityCard
        kind="started"
        description="Initializing delegation"
        activeSubAgents={0}
        totalSubAgents={5}
        timestamp="11:01:00"
      />
    ));

    expect(screen.getByTestId('card-title').textContent).toBe('Started');
  });

  it('shows description text', () => {
    render(() => (
      <DelegationActivityCard
        kind="completed"
        description="All sub-agents finished"
        activeSubAgents={3}
        totalSubAgents={3}
        timestamp="11:02:00"
      />
    ));

    const card = screen.getByTestId('delegation-card');
    expect(card.textContent).toContain('All sub-agents finished');
  });

  it('renders with correct card type attribute', () => {
    render(() => (
      <DelegationActivityCard
        kind="step"
        description="desc"
        activeSubAgents={1}
        totalSubAgents={2}
        timestamp="11:03:00"
      />
    ));

    const card = screen.getByTestId('activity-card');
    expect(card.getAttribute('data-card-type')).toBe('delegation');
  });

  it('applies dimmed styling when isDimmed is true', () => {
    render(() => (
      <DelegationActivityCard
        kind="step"
        description="desc"
        activeSubAgents={1}
        totalSubAgents={2}
        timestamp="11:04:00"
        isDimmed={true}
      />
    ));

    const card = screen.getByTestId('activity-card');
    // FEED-40: dimmed by its text colour and faded fills, never by an opacity on the card.
    expect(card.hasAttribute('data-dimmed')).toBe(true);
    expect(card.className).not.toMatch(/(^|\s)opacity-/);
  });

  it('renders timestamp', () => {
    render(() => (
      <DelegationActivityCard
        kind="step"
        description="desc"
        activeSubAgents={1}
        totalSubAgents={2}
        timestamp="15:30:45"
      />
    ));

    const timestamp = screen.getByTestId('card-timestamp');
    expect(timestamp.textContent).toBe('15:30:45');
  });
});

// =============================================================================
// OrchestrationActivityCard
// =============================================================================

describe('OrchestrationActivityCard', () => {
  afterEach(() => {
    cleanup();
  });

  it('renders each kind with a readable header label', () => {
    render(() => (
      <OrchestrationActivityCard
        kind="session_created"
        description="Created impl session"
        timestamp="12:00:00"
      />
    ));

    const activityCard = screen.getByTestId('activity-card');
    const card = screen.getByTestId('orchestration-card');
    expect(card).toBeTruthy();
    expect(activityCard.textContent).toContain('Harbor');
    expect(activityCard.textContent).toContain('session created');
  });

  it('shows description', () => {
    render(() => (
      <OrchestrationActivityCard
        kind="task_created"
        description="New implementation task"
        timestamp="12:01:00"
      />
    ));

    const card = screen.getByTestId('orchestration-card');
    expect(card.textContent).toContain('New implementation task');
  });

  it('shows target session ID when provided', () => {
    render(() => (
      <OrchestrationActivityCard
        kind="session_created"
        targetSessionId="sess-target-xyz"
        description="Created child session"
        timestamp="12:02:00"
      />
    ));

    const card = screen.getByTestId('orchestration-card');
    expect(card.textContent).toContain('sess-target-xyz');
  });

  it('wraps long session metadata and target ids in narrow timeline panels', () => {
    const longDescription =
      '[session-file:agent] Filesystem sandboxing is danger-full-access and the prompt contains realistic agent-generated session metadata.';
    const longTarget = '6fb7eb43-9d43-4a89-8483-f76831f0d646';

    render(() => (
      <OrchestrationActivityCard
        kind="session_metadata"
        targetSessionId={longTarget}
        description={longDescription}
        timestamp="12:02:00"
      />
    ));

    const activityCard = screen.getByTestId('activity-card');
    const card = screen.getByTestId('orchestration-card');
    const kind = screen.getByText('session metadata');
    const description = screen.getByText(longDescription);
    const target = screen.getByText(longTarget);

    expect(activityCard.textContent).toContain('session metadata');
    expect(card.className).toContain('min-w-0');
    expect(kind.className).toContain('break-words');
    expect(description.className).toContain('break-words');
    expect(target.className).toContain('break-all');
  });

  it('uses readable labels for dogfood log and tool timeline events', () => {
    render(() => (
      <OrchestrationActivityCard
        kind="session_log_info"
        description="[session-file:agent] Still compiling test binaries"
        timestamp="12:02:00"
      />
    ));

    const activityCard = screen.getByTestId('activity-card');
    expect(activityCard.textContent).toContain('session log');
    expect(activityCard.textContent).not.toContain('session_log_info');
    expect(screen.getByText('Harbor')).toBeTruthy();
    expect(screen.getByText('session log')).toBeTruthy();

    cleanup();

    render(() => (
      <OrchestrationActivityCard
        kind="tool_started"
        description="Tool started: exec_command"
        timestamp="12:03:00"
      />
    ));

    const toolCard = screen.getByTestId('activity-card');
    expect(toolCard.textContent).toContain('tool started');
    expect(toolCard.textContent).not.toContain('tool_started');
  });

  it('preserves multiline session log output in a preformatted block', () => {
    const message = [
      'Agent process output:',
      'stderr tail (last 8192 bytes):',
      'AH_DIAGNOSTIC_TAIL_STDERR_MARKER account-model-smoke',
      'Error: Failed to parse initialize response as JSON',
    ].join('\n');

    render(() => (
      <OrchestrationActivityCard
        kind="session_log_error"
        description={message}
        timestamp="12:02:00"
      />
    ));

    const logMessage = screen.getByTestId('session-log-message');
    expect(logMessage.tagName).toBe('PRE');
    expect(logMessage.className).toContain('whitespace-pre-wrap');
    expect(logMessage.textContent).toBe(message);
  });

  it('does not show target section when no targetSessionId', () => {
    render(() => (
      <OrchestrationActivityCard
        kind="milestone_updated"
        description="Updated milestone"
        timestamp="12:03:00"
      />
    ));

    // Target label should not appear
    const card = screen.getByTestId('orchestration-card');
    expect(card.textContent).not.toContain('Target:');
  });

  it('renders with correct card type attribute', () => {
    render(() => (
      <OrchestrationActivityCard
        kind="review_requested"
        description="Requesting review"
        timestamp="12:04:00"
      />
    ));

    const card = screen.getByTestId('activity-card');
    expect(card.getAttribute('data-card-type')).toBe('orchestration');
  });

  it('renders different kinds correctly', () => {
    const kinds = [
      'task_created',
      'session_created',
      'snapshot_created',
      'branch_created',
      'milestone_updated',
      'review_requested',
      'memory_updated',
      'specs_searched',
      'prompt_sent',
      'session_cancelled',
    ];

    for (const kind of kinds) {
      const readableKind = kind.replace(/_/g, ' ');
      render(() => (
        <OrchestrationActivityCard
          kind={kind}
          description={`Testing ${readableKind}`}
          timestamp="12:05:00"
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.textContent).toContain(readableKind);
      expect(card.textContent).not.toContain(kind);
      cleanup();
    }
  });

  it('applies dimmed styling when isDimmed is true', () => {
    render(() => (
      <OrchestrationActivityCard
        kind="prompt_sent"
        description="Sent prompt"
        timestamp="12:06:00"
        isDimmed={true}
      />
    ));

    const card = screen.getByTestId('activity-card');
    // FEED-40: dimmed by its text colour and faded fills, never by an opacity on the card.
    expect(card.hasAttribute('data-dimmed')).toBe(true);
    expect(card.className).not.toMatch(/(^|\s)opacity-/);
  });

  it('renders timestamp', () => {
    render(() => (
      <OrchestrationActivityCard
        kind="prompt_sent"
        description="Sent prompt"
        timestamp="16:45:10"
      />
    ));

    const timestamp = screen.getByTestId('card-timestamp');
    expect(timestamp.textContent).toBe('16:45:10');
  });
});
