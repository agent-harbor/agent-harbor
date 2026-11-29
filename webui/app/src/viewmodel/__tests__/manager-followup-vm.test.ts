/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for ManagerFollowupVM.
 *
 * Pure VM tests — no Solid signals, no DOM, no rendering. Verifies state
 * transitions for the live-agents row, the popup, and the submit pipeline.
 */

import { describe, it, expect, vi } from 'vitest';
import { ManagerFollowupVM, deriveActiveAgents } from '../manager-followup-vm';
import type { ActiveAgent } from '@agent-harbor/webui-shared/components/task-details/agent-roles';
import type { TaskSessionInfo } from '@agent-harbor/rest-client';

const mgr: ActiveAgent = { id: 'm', role: 'manager', label: 'Manager', status: 'running' };
const rev: ActiveAgent = { id: 'r', role: 'reviewer', label: 'Sec', status: 'running' };
const impl: ActiveAgent = { id: 'i', role: 'implementation', label: 'Impl', status: 'running' };

describe('ManagerFollowupVM', () => {
  describe('Active agents', () => {
    it('defaults focusedAgentId to the first non-manager agent', () => {
      const vm = new ManagerFollowupVM({ initialActiveAgents: [mgr, rev] });
      expect(vm.focusedAgentId).toBe('r');
    });

    it('falls back to the manager id when no leaves exist', () => {
      const vm = new ManagerFollowupVM({ initialActiveAgents: [mgr] });
      expect(vm.focusedAgentId).toBe('m');
    });

    it('separates manager from leaf agents', () => {
      const vm = new ManagerFollowupVM({ initialActiveAgents: [mgr, rev, impl] });
      expect(vm.managerAgent?.id).toBe('m');
      expect(vm.leafAgents.map(a => a.id)).toEqual(['r', 'i']);
    });

    it('re-points focused agent when it disappears from the live list', () => {
      const vm = new ManagerFollowupVM({
        initialActiveAgents: [mgr, rev, impl],
        initialFocusedAgentId: 'r',
      });
      vm.setActiveAgents([mgr, impl]);
      expect(vm.focusedAgentId).toBe('i');
    });

    it('ignores setFocusedAgentId for unknown ids', () => {
      const vm = new ManagerFollowupVM({ initialActiveAgents: [mgr, rev] });
      vm.setFocusedAgentId('does-not-exist');
      expect(vm.focusedAgentId).toBe('r');
    });
  });

  describe('Popup', () => {
    it('toggles open/closed', () => {
      const vm = new ManagerFollowupVM({ initialActiveAgents: [mgr, rev] });
      expect(vm.isPopupOpen).toBe(false);
      vm.togglePopup();
      expect(vm.isPopupOpen).toBe(true);
      vm.togglePopup();
      expect(vm.isPopupOpen).toBe(false);
    });

    it('openPopup is idempotent', () => {
      const vm = new ManagerFollowupVM();
      vm.openPopup();
      vm.openPopup();
      expect(vm.isPopupOpen).toBe(true);
    });
  });

  describe('Submission', () => {
    it('rejects empty text without calling the submitter', async () => {
      const submitter = vi.fn(async () => undefined);
      const vm = new ManagerFollowupVM({ submitManagerInstruction: submitter });
      const ok = await vm.submitManagerInstruction('   ');
      expect(ok).toBe(false);
      expect(submitter).not.toHaveBeenCalled();
    });

    it('marks state error when no submitter is configured', async () => {
      const vm = new ManagerFollowupVM();
      const ok = await vm.submitManagerInstruction('hello');
      expect(ok).toBe(false);
      expect(vm.submissionState).toBe('error');
      expect(vm.lastError).toMatch(/submitter/i);
    });

    it('confirms and closes the popup on success', async () => {
      const submitter = vi.fn(async () => undefined);
      const vm = new ManagerFollowupVM({ submitManagerInstruction: submitter });
      vm.openPopup();
      const ok = await vm.submitManagerInstruction(' pause the security reviewer ');
      expect(ok).toBe(true);
      expect(submitter).toHaveBeenCalledWith('pause the security reviewer');
      expect(vm.submissionState).toBe('confirmed');
      expect(vm.isPopupOpen).toBe(false);
    });

    it('keeps popup open on submitter error so the user can retry', async () => {
      const submitter = vi.fn(async () => {
        throw new Error('network down');
      });
      const vm = new ManagerFollowupVM({ submitManagerInstruction: submitter });
      vm.openPopup();
      const ok = await vm.submitManagerInstruction('try this');
      expect(ok).toBe(false);
      expect(vm.submissionState).toBe('error');
      expect(vm.lastError).toBe('network down');
      expect(vm.isPopupOpen).toBe(true);
    });
  });

  describe('Textarea registration', () => {
    it('calls focus() on the registered element', () => {
      const focus = vi.fn();
      const fake = { focus } as unknown as HTMLTextAreaElement;
      const vm = new ManagerFollowupVM();
      vm.registerTextarea(fake);
      vm.focusTextarea();
      expect(focus).toHaveBeenCalledTimes(1);
    });

    it('focusTextarea is a no-op when no element is registered', () => {
      const vm = new ManagerFollowupVM();
      expect(() => vm.focusTextarea()).not.toThrow();
    });
  });
});

// =============================================================================
// deriveActiveAgents
// =============================================================================

function s(partial: Partial<TaskSessionInfo>): TaskSessionInfo {
  return {
    id: 'x',
    status: 'running',
    started_at: '2026-05-11T00:00:00Z',
    ...partial,
  };
}

describe('deriveActiveAgents', () => {
  it('keeps the manager even when status is not "running"', () => {
    const out = deriveActiveAgents([s({ id: 'm', role: 'manager', status: 'completed' })]);
    expect(out).toHaveLength(1);
    expect(out[0]!.role).toBe('manager');
    expect(out[0]!.status).toBe('completed');
  });

  it('drops completed leaf sessions', () => {
    const out = deriveActiveAgents([
      s({ id: 'm', role: 'manager', status: 'running' }),
      s({ id: 'r', role: 'reviewer', status: 'completed' }),
      s({ id: 'i', role: 'implementation', status: 'running' }),
    ]);
    expect(out.map(a => a.id).sort()).toEqual(['i', 'm']);
  });

  it('keeps paused/queued leaves (still actionable)', () => {
    const out = deriveActiveAgents([
      s({ id: 'r1', role: 'reviewer', status: 'queued' }),
      s({ id: 'r2', role: 'reviewer', status: 'paused' }),
    ]);
    expect(out).toHaveLength(2);
  });

  it('coerces "stopped" / "cancelled" to "failed" for the avatar pulse', () => {
    const out = deriveActiveAgents([
      s({ id: 'm', role: 'manager', status: 'stopped' }),
      s({ id: 'i', role: 'implementation', status: 'cancelled' }),
    ]);
    // Manager is kept (always-on), impl is dropped (not actionable).
    expect(out.map(a => a.id)).toEqual(['m']);
    expect(out[0]!.status).toBe('failed');
  });

  it('drops sessions with no role', () => {
    const out = deriveActiveAgents([s({ id: 'm', status: 'running' })]);
    expect(out).toEqual([]);
  });

  it('derives label from the first line of the prompt', () => {
    const out = deriveActiveAgents([
      s({
        id: 'i',
        role: 'implementation',
        status: 'running',
        prompt: 'Refactor auth module\nDetails below…',
      }),
    ]);
    expect(out[0]!.label).toBe('Refactor auth module');
  });
});
