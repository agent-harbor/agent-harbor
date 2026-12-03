/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Reading an agent's terminal prompt from the one `agent_question` shape
 * (specs/Agent-Question-Automation.md AQA-AREQ4; specs/REST-Service/API.md
 * § "The held prompt"). The card (AgentQuestionCard) draws every prompt kind
 * from what these functions return; nothing here is per agent.
 *
 * Events recorded before AQA-AREQ4 carry no `promptKind`, `command` or
 * `danger`, and no option ids. They are read the way the recorder wrote them:
 * a request id `<session>:safety-prompt:<n>` is a safety prompt whose prompt is
 * `<reason>\n\n<command>` (`safety_park_events` in
 * crates/ah-tui/src/native_tui_question_pipe.rs), options that carry a
 * `permission` are a permission gate, and an option without an id is answered
 * by its label (the answer route matches either).
 */

import type {
  AgentPromptKind,
  SessionAgentQuestionKind,
  SessionAgentQuestionOption,
} from '@agent-harbor/rest-client';

/** What a card needs to read a prompt, whatever carried it. */
export interface AgentPromptFields {
  request: string;
  kind: SessionAgentQuestionKind;
  prompt: string;
  options?: SessionAgentQuestionOption[] | undefined;
  promptKind?: AgentPromptKind | undefined;
  command?: string | undefined;
  danger?: { class: string; reason: string } | undefined;
}

const SAFETY_REQUEST = /:safety-prompt:\d+$/;

/** Which prompt this is: the event's `promptKind`, else read as the recorder wrote it. */
export function promptKindOf(prompt: AgentPromptFields): AgentPromptKind {
  if (prompt.promptKind) return prompt.promptKind;
  if (SAFETY_REQUEST.test(prompt.request)) return 'safety';
  if ((prompt.options ?? []).some(option => option.permission)) return 'permission';
  return 'question';
}

/** The id an answer names the option by: its id, else (an older event) its label. */
export function optionKey(option: SessionAgentQuestionOption): string {
  return option.id ?? option.label;
}

/** An older event's safety prompt text: `<reason>\n\n<command>`. */
function splitLegacySafety(prompt: string): { reason: string; command?: string } {
  const at = prompt.indexOf('\n\n');
  if (at < 0) return { reason: prompt };
  const command = prompt.slice(at + 2).trim();
  return command ? { reason: prompt.slice(0, at), command } : { reason: prompt.slice(0, at) };
}

/** The exact command a permission or safety prompt guards, when the event carries it. */
export function guardedCommand(prompt: AgentPromptFields): string | undefined {
  if (prompt.command) return prompt.command;
  if (promptKindOf(prompt) === 'safety' && !prompt.danger) {
    return splitLegacySafety(prompt.prompt).command;
  }
  return undefined;
}

/**
 * The question line to show. An older safety event put the reason and the
 * command into its prompt; the card shows the command apart, so only the
 * reason stays.
 */
export function promptText(prompt: AgentPromptFields): string {
  if (promptKindOf(prompt) === 'safety' && !prompt.command && !prompt.danger) {
    return splitLegacySafety(prompt.prompt).reason;
  }
  return prompt.prompt;
}

/** The danger sentence of a safety prompt: its `danger.reason`, else the older prompt's reason line. */
export function dangerReason(prompt: AgentPromptFields): string | undefined {
  if (promptKindOf(prompt) !== 'safety') return undefined;
  return prompt.danger?.reason ?? splitLegacySafety(prompt.prompt).reason;
}

const APPROVING_LABEL = /^\s*(yes|allow|run|approve|proceed|accept|ok)\b/i;

/**
 * Whether choosing `option` lets the guarded operation run. Its `permission`
 * says so; an older event's option of a permission or safety prompt without
 * one is read from its label (`Yes`, `Allow once`, `Run (once)`).
 */
export function optionApproves(option: SessionAgentQuestionOption, kind: AgentPromptKind): boolean {
  if (option.permission) return option.permission.startsWith('allow');
  if (kind !== 'safety' && kind !== 'permission') return false;
  return APPROVING_LABEL.test(option.label);
}

/** The option whose preview the card shows: the chosen one, else the first that has one. */
export function previewOption(
  options: SessionAgentQuestionOption[],
  chosen: string | undefined,
): SessionAgentQuestionOption | undefined {
  const picked = chosen === undefined ? undefined : options.find(o => optionKey(o) === chosen);
  if (picked?.preview) return picked;
  if (picked) return undefined;
  return options.find(option => option.preview);
}

/** A refusal reason after which answering again cannot help (AQA-AREQ3). */
export function refusalClosesPrompt(reason: string | undefined): boolean {
  return reason === 'question_not_held' || reason === 'session_closed';
}
