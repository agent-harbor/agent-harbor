/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The composer's completion service over the REST API (specs/WebUI-PRD.md
 * WAC-AREQ6): `GET /api/v1/autocomplete`, which completes where the prompt
 * goes (a new task's repository or workspace, a running session's own
 * workspace) and ranks on the server. Until the server serves that route
 * (a 404 or 405), the per-repository `GET /api/v1/repositories/{id}/autocomplete`
 * answers for the repository the context names, mapped to the same rows;
 * with no repository to ask, the menu says why (WAC-AREQ7). The prompt
 * history is `GET /api/v1/prompt-history`, with no fallback.
 */

import {
  ApiClientError,
  type ComposerAutocompleteQuery,
  type ComposerAutocompleteResponse,
  type PromptHistoryQuery,
  type PromptHistoryResponse,
  type RepositoryAutocompleteQuery,
  type RepositoryAutocompleteResponse,
} from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { canonicalRepositoryUrl } from '@agent-harbor/webui-shared/state/repository-catalog';
import type {
  CompletionContext,
  CompletionItem,
  CompletionRequest,
  CompletionResult,
  ComposerAutocompleteService,
  HistoryResult,
  TriggerKind,
} from '@agent-harbor/webui-shared/viewmodel/autocomplete-vm';

/** What the service needs of the REST client (`apiClient` satisfies it). */
export interface ComposerAutocompleteClient {
  composerAutocomplete(
    query: ComposerAutocompleteQuery,
    init?: { signal?: AbortSignal },
  ): Promise<ComposerAutocompleteResponse>;
  repositoryAutocomplete(
    repositoryId: string,
    query: RepositoryAutocompleteQuery,
    init?: { signal?: AbortSignal },
  ): Promise<RepositoryAutocompleteResponse>;
  promptHistory(
    query: PromptHistoryQuery,
    init?: { signal?: AbortSignal },
  ): Promise<PromptHistoryResponse>;
  listRepositories(params?: {
    tenantId?: string;
    projectId?: string;
  }): Promise<{ items: Array<{ id: string; url?: string | null }> }>;
}

const TRIGGER_CHAR: Record<TriggerKind, string> = { at: '@', slash: '/', backtick: '`', term: '' };

const routeMissing = (error: unknown) =>
  error instanceof ApiClientError &&
  (error.status === 404 || error.status === 405) &&
  !error.apiError;

const describe = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** The per-repository route's lists, as the composer's rows (the fallback). */
export function rowsFromRepositoryAutocomplete(
  trigger: TriggerKind,
  response: RepositoryAutocompleteResponse,
): CompletionItem[] {
  const char = TRIGGER_CHAR[trigger];
  switch (trigger) {
    case 'at':
      return (response.files ?? []).map(file => {
        const directory = file.type === 'directory' || file.path.endsWith('/');
        const path = directory && !file.path.endsWith('/') ? `${file.path}/` : file.path;
        return {
          label: path,
          replacement: `${char}${path}`,
          kind: directory ? 'directory' : 'workspace-file',
          score: file.relevanceScore,
        };
      });
    case 'slash':
      return (response.workflows ?? []).map(workflow => ({
        label: workflow.name,
        replacement: `${char}${workflow.name}`,
        kind: 'workflow' as const,
        ...(workflow.description ? { detail: workflow.description } : {}),
        score: workflow.relevanceScore,
      }));
    case 'backtick':
      return (response.commands ?? []).map(command => ({
        label: command.command,
        replacement: `${char}${command.command}${char}`,
        kind: 'command' as const,
        ...(command.description || command.subcommands?.length
          ? { detail: command.description ?? command.subcommands!.join(' · ') }
          : {}),
        score: command.relevanceScore,
      }));
    case 'term':
      return (response['workspace-terms'] ?? []).map(term => ({
        label: term.term,
        replacement: term.term,
        kind: 'term' as const,
        ...(term.context ? { detail: term.context } : {}),
        score: term.relevanceScore,
      }));
  }
}

const REPOSITORY_TYPES: Record<TriggerKind, NonNullable<RepositoryAutocompleteQuery['types']>> = {
  at: ['files'],
  slash: ['workflows'],
  backtick: ['commands'],
  term: ['workspace-terms'],
};

export interface RestComposerAutocompleteOptions {
  /** The listing's scope, as the dashboard's catalog sends it. */
  scope?: () => { tenantId?: string; projectId?: string };
}

export function createRestComposerAutocomplete(
  client: ComposerAutocompleteClient,
  options: RestComposerAutocompleteOptions = {},
): ComposerAutocompleteService {
  /** Learned once: the server lacks `GET /api/v1/autocomplete`. */
  let composerRouteMissing = false;
  let repositories: Promise<Array<{ id: string; url?: string | null }>> | null = null;
  const listRepositories = () => {
    repositories ??= client.listRepositories(options.scope?.()).then(
      page => page.items,
      error => {
        repositories = null;
        throw error;
      },
    );
    return repositories;
  };

  /** The repository the per-repository fallback asks: named, by URL, else the most recent. */
  const repositoryFor = async (context: CompletionContext): Promise<string | undefined> => {
    if (context.repositoryId) return context.repositoryId;
    const items = await listRepositories();
    if (context.repositoryUrl) {
      const wanted = canonicalRepositoryUrl(context.repositoryUrl);
      return items.find(r => canonicalRepositoryUrl(r.url) === wanted)?.id;
    }
    // A new conversation names no repository (WHOME-AREQ4): the most recently
    // used one, the catalog's first.
    return context.mode === 'new-task' ? items[0]?.id : undefined;
  };

  const fallback = async (
    request: CompletionRequest,
    signal?: AbortSignal,
  ): Promise<CompletionResult> => {
    if (request.trigger === 'backtick' && request.context.mode === 'session') {
      return { status: 'ok', items: [] };
    }
    let repositoryId: string | undefined;
    try {
      repositoryId = await repositoryFor(request.context);
    } catch (error) {
      const detail = describe(error);
      return {
        status: 'unavailable',
        reason: format(
          t({
            comment: 'detail: the error the server or browser reported, verbatim',
          })`Could not list the repositories: ${detail}`,
        ),
      };
    }
    if (!repositoryId) {
      return {
        status: 'unavailable',
        reason:
          request.context.mode === 'session'
            ? format(
                t`This session's repository is not indexed on the server, and the server has no session completion yet.`,
              )
            : format(t`No indexed repository to complete from.`),
      };
    }
    const response = await client.repositoryAutocomplete(
      repositoryId,
      { q: request.needle, types: REPOSITORY_TYPES[request.trigger], limit: request.limit },
      signal ? { signal } : undefined,
    );
    return { status: 'ok', items: rowsFromRepositoryAutocomplete(request.trigger, response) };
  };

  return {
    async complete(request, signal) {
      if (!composerRouteMissing) {
        const { context } = request;
        try {
          const response = await client.composerAutocomplete(
            {
              trigger: request.trigger,
              needle: request.needle,
              mode: context.mode,
              ...(context.sessionId ? { sessionId: context.sessionId } : {}),
              ...(context.repositoryId ? { repositoryId: context.repositoryId } : {}),
              ...(context.branch ? { branch: context.branch } : {}),
              ...(context.workspaceId ? { workspaceId: context.workspaceId } : {}),
              limit: request.limit,
            },
            signal ? { signal } : undefined,
          );
          return {
            status: 'ok',
            items: response.items.map(item => ({
              label: item.label,
              replacement: item.replacement,
              kind: item.kind,
              ...(item.detail ? { detail: item.detail } : {}),
              score: item.score,
            })),
          };
        } catch (error) {
          if (!routeMissing(error)) {
            return { status: 'unavailable', reason: describe(error) };
          }
          composerRouteMissing = true;
        }
      }
      try {
        return await fallback(request, signal);
      } catch (error) {
        return { status: 'unavailable', reason: describe(error) };
      }
    },

    async history(context, signal): Promise<HistoryResult> {
      try {
        const response = await client.promptHistory(
          {
            mode: context.mode,
            ...(context.sessionId ? { sessionId: context.sessionId } : {}),
            ...(context.repositoryId ? { repositoryId: context.repositoryId } : {}),
            ...(context.workspaceId ? { workspaceId: context.workspaceId } : {}),
            limit: 50,
          },
          signal ? { signal } : undefined,
        );
        return { status: 'ok', prompts: response.items.map(item => item.text) };
      } catch (error) {
        return {
          status: 'unavailable',
          reason: routeMissing(error)
            ? format(t`The server has no prompt history yet (GET /api/v1/prompt-history).`)
            : describe(error),
        };
      }
    },
  };
}
