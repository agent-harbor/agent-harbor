/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { OpenIdePreference } from '../api.js';
import { format, t } from '../l10n';

export type { OpenIdePreference };

export type PlatformConnectionMode = 'local' | 'self_hosted' | 'hosted';

export interface OpenIdeOption {
  id: OpenIdePreference;
  label: string;
  cliCommand: string;
}

export interface OpenIdeWorkspaceHint {
  mountPath?: string | null;
  host?: string | null;
  devcontainerDetails?: unknown;
}

export interface OpenIdeTaskLinkInput {
  taskId: string;
  sessionId?: string | null;
  workspace?: OpenIdeWorkspaceHint | null;
  idePreference?: unknown;
}

export interface RemoteIdeInstructions {
  sshCommand: string;
  ideCommand: string;
  workspacePath: string;
  host: string;
  ide: OpenIdeOption;
  devcontainerName?: string;
  devcontainerWorkspace?: string;
}

export class OpenIdeDeepLinkError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'OpenIdeDeepLinkError';
  }
}

export const DEFAULT_OPEN_IDE_PREFERENCE: OpenIdePreference = 'vscode';

// The labels are product names, which stay untranslated (glossary).
export const OPEN_IDE_OPTIONS = [
  { id: 'vscode', label: 'VS Code', cliCommand: 'code' },
  { id: 'cursor', label: 'Cursor', cliCommand: 'cursor' },
  { id: 'windsurf', label: 'Windsurf', cliCommand: 'windsurf' },
] as const satisfies readonly OpenIdeOption[];

const OPEN_IDE_OPTION_BY_ID = new Map<OpenIdePreference, OpenIdeOption>(
  OPEN_IDE_OPTIONS.map(option => [option.id, option]),
);

const TASK_ID_PATTERN = /^[A-Za-z0-9_-]{6,128}$/;
const SAFE_REMOTE_HOST_PATTERN = /^[A-Za-z0-9](?:[A-Za-z0-9._-]*[A-Za-z0-9])?(?::[0-9]{1,5})?$/;

export function isOpenIdePreference(value: unknown): value is OpenIdePreference {
  return value === 'vscode' || value === 'cursor' || value === 'windsurf';
}

export function normalizeOpenIdePreference(value: unknown): OpenIdePreference {
  if (value === 'vscode' || value === 'cursor' || value === 'windsurf') return value;
  return DEFAULT_OPEN_IDE_PREFERENCE;
}

export function getOpenIdeOption(value: unknown): OpenIdeOption {
  const preference = normalizeOpenIdePreference(value);
  return OPEN_IDE_OPTION_BY_ID.get(preference) ?? OPEN_IDE_OPTIONS[0]!;
}

export function isLocalConnectionMode(mode: PlatformConnectionMode): boolean {
  return mode === 'local';
}

function normalizeTaskId(taskId: string): string {
  const normalized = taskId.trim();
  if (!TASK_ID_PATTERN.test(normalized)) {
    // Shown to the user by the Open in IDE button.
    throw new OpenIdeDeepLinkError(
      format(t`Task id must contain 6-128 letters, numbers, underscores, or hyphens.`),
    );
  }
  return normalized;
}

function normalizeOptionalToken(value: string | null | undefined): string | undefined {
  if (value == null) return undefined;
  const normalized = value.trim();
  return TASK_ID_PATTERN.test(normalized) ? normalized : undefined;
}

function normalizeSafeText(value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined;
  const normalized = value.trim();
  if (
    normalized === '' ||
    normalized.includes('\0') ||
    normalized.includes('\r') ||
    normalized.includes('\n')
  ) {
    return undefined;
  }
  return normalized;
}

function normalizeRemoteHost(value: string | null | undefined): string | undefined {
  const normalized = normalizeSafeText(value);
  if (!normalized) return undefined;
  return SAFE_REMOTE_HOST_PATTERN.test(normalized) ? normalized : undefined;
}

function getObjectField(value: unknown, fieldNames: readonly string[]): unknown {
  if (typeof value !== 'object' || value === null) return undefined;
  const record = value as Record<string, unknown>;
  for (const fieldName of fieldNames) {
    if (record[fieldName] !== undefined) return record[fieldName];
  }
  return undefined;
}

function getDevcontainerName(devcontainerDetails: unknown): string | undefined {
  return normalizeSafeText(
    getObjectField(devcontainerDetails, [
      'name',
      'containerName',
      'container_name',
      'service',
      'serviceName',
      'service_name',
    ]),
  );
}

function getDevcontainerWorkspace(devcontainerDetails: unknown): string | undefined {
  return normalizeSafeText(
    getObjectField(devcontainerDetails, [
      'workspaceFolder',
      'workspace_folder',
      'workspacePath',
      'workspace_path',
    ]),
  );
}

/**
 * Build the local browser URL that hands a task open request to the registered
 * Agent Harbor URL-scheme handler. This intentionally emits only
 * `agent-harbor://task/...` URLs; editor filesystem URLs are owned by the
 * separate Editor Support milestones.
 *
 * Without a valid editor the link says `ide=ask`: the app uses the user's
 * stored editor or asks once (Handling-AH-URL-Scheme.md AUL-AREQ3). The app
 * reads the machine and the folder from the session, not from the
 * `workspace`/`host` hints here, which only older apps' links carried.
 */
export function buildOpenIdeTaskUrl(input: OpenIdeTaskLinkInput): string {
  const taskId = normalizeTaskId(input.taskId);
  const ide = isOpenIdePreference(input.idePreference) ? input.idePreference : 'ask';
  const sessionId = normalizeOptionalToken(input.sessionId);
  const workspacePath = normalizeSafeText(input.workspace?.mountPath);
  const host = normalizeRemoteHost(input.workspace?.host);
  const devcontainerName = getDevcontainerName(input.workspace?.devcontainerDetails);
  const devcontainerWorkspace = getDevcontainerWorkspace(input.workspace?.devcontainerDetails);

  const params = new URLSearchParams();
  params.set('ide', ide);
  if (sessionId) params.set('session', sessionId);
  if (workspacePath) params.set('workspace', workspacePath);
  if (host) params.set('host', host);
  if (devcontainerName) params.set('container', devcontainerName);
  if (devcontainerWorkspace) params.set('devcontainerWorkspace', devcontainerWorkspace);

  const query = params.toString();
  return `agent-harbor://task/${taskId}${query ? `?${query}` : ''}`;
}

function shellQuote(value: string): string {
  return `'${value.replaceAll("'", "'\"'\"'")}'`;
}

export function buildRemoteIdeInstructions(input: OpenIdeTaskLinkInput): RemoteIdeInstructions {
  const ide = getOpenIdeOption(input.idePreference);
  const host = normalizeRemoteHost(input.workspace?.host) ?? '<executor-host>';
  const workspacePath =
    getDevcontainerWorkspace(input.workspace?.devcontainerDetails) ??
    normalizeSafeText(input.workspace?.mountPath) ??
    '~';
  const devcontainerName = getDevcontainerName(input.workspace?.devcontainerDetails);
  const devcontainerWorkspace = getDevcontainerWorkspace(input.workspace?.devcontainerDetails);

  return {
    sshCommand: `ssh ${host}`,
    ideCommand: `${ide.cliCommand} --remote ssh-remote+${host} ${shellQuote(workspacePath)}`,
    workspacePath,
    host,
    ide,
    ...(devcontainerName ? { devcontainerName } : {}),
    ...(devcontainerWorkspace ? { devcontainerWorkspace } : {}),
  };
}
