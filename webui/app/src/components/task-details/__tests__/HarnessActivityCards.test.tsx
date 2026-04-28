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
} from '../HarnessActivityCards';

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

    const card = screen.getByTestId('sub-agent-card');
    expect(card).toBeTruthy();
    expect(card.textContent).toContain('sess-child-1');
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
    expect(card.classList.contains('opacity-50')).toBe(true);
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

    const card = screen.getByTestId('delegation-card');
    expect(card.textContent).toMatch(/started/i);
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
    expect(card.classList.contains('opacity-50')).toBe(true);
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

  it('renders each kind with correct icon', () => {
    render(() => (
      <OrchestrationActivityCard
        kind="session_created"
        description="Created impl session"
        timestamp="12:00:00"
      />
    ));

    const card = screen.getByTestId('orchestration-card');
    expect(card).toBeTruthy();
    expect(card.textContent).toContain('session_created');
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
      render(() => (
        <OrchestrationActivityCard
          kind={kind}
          description={`Testing ${kind}`}
          timestamp="12:05:00"
        />
      ));

      const card = screen.getByTestId('orchestration-card');
      expect(card.textContent).toContain(kind);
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
    expect(card.classList.contains('opacity-50')).toBe(true);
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
