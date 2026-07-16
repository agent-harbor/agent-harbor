/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';

import type { LoginRequest } from '@agent-harbor/rest-client';
import {
  LoginRequestVM,
  defaultNovncPath,
  isLocalDesktopSurface,
  isTerminalLoginStatus,
  loginSurfaceEmbedUrl,
} from './login-request-vm.js';

function request(patch: Partial<LoginRequest> & Pick<LoginRequest, 'id'>): LoginRequest {
  return {
    id: patch.id,
    provider: patch.provider ?? 'gemini',
    status: patch.status ?? 'pending',
    profilePath: patch.profilePath ?? '/tmp/profile',
    createdAt: patch.createdAt ?? '2026-07-16T10:00:00Z',
    links: patch.links ?? {
      self: `/api/v1/login-requests/${patch.id}`,
      transition: `/api/v1/login-requests/${patch.id}/transition`,
    },
    ...(patch.surface !== undefined ? { surface: patch.surface } : {}),
    ...(patch.taskId !== undefined ? { taskId: patch.taskId } : {}),
    ...(patch.error !== undefined ? { error: patch.error } : {}),
  };
}

describe('login-request-vm pure helpers', () => {
  it('classifies terminal statuses', () => {
    expect(isTerminalLoginStatus('pending')).toBe(false);
    expect(isTerminalLoginStatus('completed')).toBe(true);
    expect(isTerminalLoginStatus('expired')).toBe(true);
    expect(isTerminalLoginStatus('withdrawn')).toBe(true);
  });

  it('derives the request-scoped /novnc/ embed URL for a RemoteView surface', () => {
    const req = request({ id: 'abc', surface: { kind: 'remoteView' } });
    expect(loginSurfaceEmbedUrl(req)).toBe(defaultNovncPath('abc'));
    expect(loginSurfaceEmbedUrl(req)).toContain('/novnc/abc/');
  });

  it('prefers an explicit surface.webClientUrl when present', () => {
    const req = request({
      id: 'abc',
      surface: { kind: 'remoteView', webClientUrl: '/novnc/abc/vnc.html?custom=1' },
    });
    expect(loginSurfaceEmbedUrl(req)).toBe('/novnc/abc/vnc.html?custom=1');
  });

  it('returns no iframe URL for a LocalDesktop surface', () => {
    const req = request({ id: 'abc', surface: { kind: 'localDesktop' } });
    expect(loginSurfaceEmbedUrl(req)).toBeUndefined();
    expect(isLocalDesktopSurface(req)).toBe(true);
  });

  it('falls back to the request-scoped proxy when no structured surface is present', () => {
    const req = request({ id: 'abc' });
    expect(loginSurfaceEmbedUrl(req)).toBe(defaultNovncPath('abc'));
  });
});

describe('LoginRequestVM', () => {
  it('sorts pending requests ahead of terminal ones', () => {
    const vm = new LoginRequestVM({
      initialRequests: [
        request({ id: 'done', status: 'completed' }),
        request({ id: 'live', status: 'pending' }),
      ],
    });
    expect(vm.requests.map(r => r.id)).toEqual(['live', 'done']);
    expect(vm.pendingCount).toBe(1);
    expect(vm.hasPending).toBe(true);
  });

  it('cancel transitions to withdrawn and drops the card', async () => {
    const transitionRequest = vi.fn(async () => 'withdrawn' as const);
    const vm = new LoginRequestVM({
      initialRequests: [request({ id: 'r1', status: 'pending' })],
      transitionRequest,
    });

    expect(vm.canCancel('r1')).toBe(true);
    const ok = await vm.cancel('r1');
    expect(ok).toBe(true);
    expect(transitionRequest).toHaveBeenCalledWith('r1', { status: 'withdrawn' });
    expect(vm.getRequest('r1')).toBeUndefined();
    expect(vm.hasPending).toBe(false);
  });

  it('cannot cancel a non-pending request', () => {
    const vm = new LoginRequestVM({
      initialRequests: [request({ id: 'r1', status: 'completed' })],
    });
    expect(vm.canCancel('r1')).toBe(false);
  });

  it('keeps the card and surfaces the error on a cancel failure', async () => {
    const transitionRequest = vi.fn(async () => {
      throw new Error('network down');
    });
    const vm = new LoginRequestVM({
      initialRequests: [request({ id: 'r1', status: 'pending' })],
      transitionRequest,
    });

    const ok = await vm.cancel('r1');
    expect(ok).toBe(false);
    expect(vm.getError('r1')).toContain('network down');
    expect(vm.getRequest('r1')).toBeDefined();
    expect(vm.getCancelState('r1')).toBe('error');
  });

  it('surfaces an inline carry error from the record while pending', () => {
    const vm = new LoginRequestVM({
      initialRequests: [
        request({ id: 'r1', status: 'pending', error: 'automation profile not authenticated' }),
      ],
    });
    expect(vm.getError('r1')).toBe('automation profile not authenticated');
    expect(vm.isPending('r1')).toBe(true);
  });

  it('refresh replaces the set from the injected fetcher', async () => {
    const vm = new LoginRequestVM({
      fetchRequests: async () => [request({ id: 'r2', status: 'pending' })],
    });
    await vm.refresh();
    expect(vm.requests.map(r => r.id)).toEqual(['r2']);
  });

  it('marks completed and dismiss removes a request', () => {
    const vm = new LoginRequestVM({
      initialRequests: [request({ id: 'r1', status: 'completed' })],
    });
    expect(vm.isCompleted('r1')).toBe(true);
    vm.dismiss('r1');
    expect(vm.getRequest('r1')).toBeUndefined();
  });
});
