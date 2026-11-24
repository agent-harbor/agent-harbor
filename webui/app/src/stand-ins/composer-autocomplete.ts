/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The composer's completion service as stories and tests get it (WTA-AREQ10):
 * an in-memory workspace answering as `GET /api/v1/autocomplete` would, by
 * mode (WAC-AREQ2): a new task completes the repository's files, its
 * workflows and shell commands; a running session completes the session's
 * workspace (with the files the agent added), the agent's commands and the
 * workflows, and has no shell palette. `unavailable` gives the designed
 * state of a server without the route and with no repository to fall back to.
 */

import {
  fuzzyScore,
  type CompletionItem,
  type ComposerAutocompleteService,
} from '@agent-harbor/webui-shared/viewmodel/autocomplete-vm';

export const STAND_IN_REPOSITORY_FILES = [
  'README.md',
  'Cargo.toml',
  'crates/ah-core/src/autocomplete.rs',
  'crates/ah-core/src/lib.rs',
  'crates/ah-rest-server/src/handlers/repositories.rs',
  'crates/ah-rest-server/src/services.rs',
  'crates/ah-tui/src/view_model/autocomplete/mod.rs',
  'specs/WebUI-PRD.md',
  'specs/Task-Entry-TUI-PRD.md',
  'webui/app/src/pages/home/home-page-vm.ts',
  'webui/shared/src/components/task-details/InstructionsCard.tsx',
  'webui/shared/src/viewmodel/autocomplete-vm.ts',
];

/** What the session's agent added in its own workspace (not in the repository yet). */
export const STAND_IN_SESSION_FILES = [
  'webui/shared/src/components/task-details/AutocompleteMenu.tsx',
  'webui/app/src/lib/composer-autocomplete.ts',
];

export const STAND_IN_WORKFLOWS = [
  { name: 'review', description: 'Review the branch against its specs' },
  { name: 'release-notes', description: 'Draft the release notes from the merged PRs' },
  { name: 'triage', description: 'Triage the open issues of a milestone' },
  { name: 'spec-audit', description: 'Audit a spec against the code' },
];

export const STAND_IN_AGENT_COMMANDS = [
  { name: 'compact', description: 'Summarize the conversation to free context' },
  { name: 'clear', description: 'Start the agent over with an empty context' },
  { name: 'model', description: "Switch the session's model" },
  { name: 'cost', description: 'Show the spend so far' },
];

export const STAND_IN_SHELL_COMMANDS = [
  { name: 'cargo', detail: 'build · test · clippy · run' },
  { name: 'git', detail: 'status · diff · log · rebase' },
  { name: 'just', detail: 'Run a recipe of the justfile' },
  { name: 'yarn', detail: 'install · build · test' },
];

export interface StandInComposerAutocompleteOptions {
  /** `unavailable`: the menu's "no completion here" state, with this reason. */
  unavailable?: string;
  /** Every answer waits this long (the loading state). */
  delayMs?: number;
  /** The earlier prompts ↑ recalls, newest first. */
  history?: string[];
}

const rank = <T>(needle: string, rows: T[], label: (row: T) => string) =>
  rows
    .map(row => ({ row, score: fuzzyScore(needle, label(row)) }))
    .filter(r => r.score >= 0)
    .sort((a, b) => b.score - a.score || label(a.row).length - label(b.row).length);

export function createStandInComposerAutocomplete(
  options: StandInComposerAutocompleteOptions = {},
): ComposerAutocompleteService {
  const wait = (signal?: AbortSignal) =>
    new Promise<void>((resolve, reject) => {
      if (!options.delayMs) return resolve();
      const timer = setTimeout(resolve, options.delayMs);
      signal?.addEventListener('abort', () => {
        clearTimeout(timer);
        reject(new DOMException('Aborted', 'AbortError'));
      });
    });

  return {
    async complete(request, signal) {
      await wait(signal);
      if (options.unavailable) return { status: 'unavailable', reason: options.unavailable };
      const session = request.context.mode === 'session';
      const { needle, limit } = request;
      let items: CompletionItem[] = [];
      switch (request.trigger) {
        case 'at': {
          const files = session
            ? [...STAND_IN_REPOSITORY_FILES, ...STAND_IN_SESSION_FILES]
            : STAND_IN_REPOSITORY_FILES;
          items = rank(needle, files, f => f).map(({ row, score }) => ({
            label: row,
            replacement: `@${row}`,
            kind: 'workspace-file',
            ...(STAND_IN_SESSION_FILES.includes(row) ? { detail: 'added in this session' } : {}),
            score,
          }));
          break;
        }
        case 'slash': {
          const commands: CompletionItem[] = session
            ? rank(needle, STAND_IN_AGENT_COMMANDS, c => c.name).map(({ row, score }) => ({
                label: row.name,
                replacement: `/${row.name}`,
                kind: 'agent-command',
                detail: row.description,
                score: score + 1000,
              }))
            : [];
          const workflows: CompletionItem[] = rank(needle, STAND_IN_WORKFLOWS, w => w.name).map(
            ({ row, score }) => ({
              label: row.name,
              replacement: `/${row.name}`,
              kind: 'workflow',
              detail: row.description,
              score,
            }),
          );
          items = [...commands, ...workflows];
          break;
        }
        case 'backtick':
          items = session
            ? []
            : rank(needle, STAND_IN_SHELL_COMMANDS, c => c.name).map(({ row, score }) => ({
                label: row.name,
                replacement: `\`${row.name}\``,
                kind: 'command',
                detail: row.detail,
                score,
              }));
          break;
        case 'term':
          items = rank(
            needle,
            ['autocomplete', 'automation', 'autosave', 'InstructionsCard'],
            t => t,
          )
            .filter(({ row }) => row.toLowerCase().startsWith(needle.toLowerCase()))
            .map(({ row, score }) => ({ label: row, replacement: row, kind: 'term', score }));
          break;
      }
      return { status: 'ok', items: items.slice(0, limit) };
    },
    async history() {
      return { status: 'ok', prompts: options.history ?? [] };
    },
  };
}
