/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for what submitting the New Workspace template dialog does
 * (Workspace-Templates M7): create the record, then ask the server to apply the
 * template.
 *
 * Mock justification: `TemplateApplyClient` is the two-method seam of the REST
 * client. A fake stands in for it because the endpoint it would call is tested
 * over a real server in `crates/ah-rest-server/tests/workspace_template_apply.rs`;
 * what is tested here is the dialog's own decisions (what it sends, how it words
 * a refusal, that a refusal never undoes the record).
 */

import { describe, expect, it, vi } from 'vitest';
import type { ApplyWorkspaceTemplateResponse } from '@agent-harbor/rest-client';

import type { WorkspaceTemplateRequest } from '../workspace-template-picker-vm';
import {
  applyRequestOf,
  createWorkspaceAndApplyTemplate,
  describeApplied,
} from '../workspace-template-submit';

const request: WorkspaceTemplateRequest = {
  name: 'Acme Corp',
  template: 'finance-and-legal',
  overrides: { monthly_spend_cap_usd: '1000' },
  connectors: ['stripe-finance'],
  command: 'ah workspace init --template finance-and-legal',
};

function answer(
  overrides: Partial<ApplyWorkspaceTemplateResponse> = {},
): ApplyWorkspaceTemplateResponse {
  return {
    dryRun: false,
    plan: {
      root: '.',
      configuration: {
        path: '.agents/workspace.toml',
        exists: true,
        changes: [
          { key: 'a', change: 'add', new: 1 },
          { key: 'b', change: 'update', old: 1, new: 2 },
          { key: 'c', change: 'unchanged', new: 3 },
        ],
      },
      hints: ['enable the practice later'],
    },
    applied: {
      marker_written: false,
      configuration_changed: true,
      directories_created: ['specs'],
      readmes_created: ['specs/README.md'],
    },
    ...overrides,
  };
}

describe('applying the selection', () => {
  it('sends the template, overrides and connectors but no name or path', () => {
    expect(applyRequestOf(request)).toEqual({
      template: 'finance-and-legal',
      overrides: { monthly_spend_cap_usd: '1000' },
      connectors: ['stripe-finance'],
    });
  });

  it('counts the changed keys, created files and hints, and not the unchanged keys', () => {
    expect(describeApplied(answer())).toBe(
      '2 configuration keys changed and 2 directories and READMEs created. 1 setup hint to follow up.',
    );
  });

  it('creates the record, applies to its identity and reports success', async () => {
    const client = {
      createWorkspace: vi.fn().mockResolvedValue({ id: 'ws_1', name: 'Acme Corp' }),
      applyWorkspaceTemplate: vi.fn().mockResolvedValue(answer()),
    };
    const result = await createWorkspaceAndApplyTemplate(client, request);
    expect(client.createWorkspace).toHaveBeenCalledWith({ name: 'Acme Corp' });
    expect(client.applyWorkspaceTemplate).toHaveBeenCalledWith('ws_1', applyRequestOf(request));
    expect(result).toMatchObject({ workspaceId: 'ws_1', applied: true });
    expect(result.notice).toContain('was applied');
  });

  it('keeps the record and reports the reason when the server refuses to apply', async () => {
    const client = {
      createWorkspace: vi.fn().mockResolvedValue({ id: 'ws_1', name: 'Acme Corp' }),
      applyWorkspaceTemplate: vi.fn().mockRejectedValue(new Error('workspace ws_1 is not hosted')),
    };
    const result = await createWorkspaceAndApplyTemplate(client, request);
    expect(result).toMatchObject({ workspaceId: 'ws_1', applied: false });
    expect(result.notice).toContain('was created, but the server did not apply');
    expect(result.notice).toContain('workspace ws_1 is not hosted');
  });

  it('rejects, applying nothing, when the record cannot be created', async () => {
    const client = {
      createWorkspace: vi.fn().mockRejectedValue(new Error('name already used')),
      applyWorkspaceTemplate: vi.fn(),
    };
    await expect(createWorkspaceAndApplyTemplate(client, request)).rejects.toThrow(
      'name already used',
    );
    expect(client.applyWorkspaceTemplate).not.toHaveBeenCalled();
  });
});
