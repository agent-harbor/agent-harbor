/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Turn and Conversation tabs (specs/LLM-Traffic-Visualizer.md
 * LTV-AREQ4). A message is a block with a role-coloured rule, not a text
 * prefix; a long block clamps to 12 lines with "show all"; a tool call shows
 * its input as a JSON tree and links to the exchange carrying its result, and
 * a result links back to its call.
 *
 * Turn (the default tab) shows only what the request added since the
 * previous request of its thread, then the response; when the prompt was
 * rewritten rather than grown a banner says why (the cache-miss
 * explanation). Conversation is the whole request: the system prompt and the
 * tools collapsed with their sizes, earlier messages collapsed in groups that
 * expand in place, each call paired with its result.
 */

import { createContext, createMemo, createSignal, For, Show, useContext, type JSX } from 'solid-js';

import type {
  LlmTrafficBlock,
  LlmTrafficConversation,
  LlmTrafficExchangeDetail,
  LlmTrafficMessage,
} from '@agent-harbor/rest-client';

import {
  rewriteReason,
  type IndexedMessage,
  type ToolLinks,
  type TurnDelta,
} from '~/viewmodel/llm-traffic-turn';
import { compactNumber } from '~/viewmodel/llm-traffic-table';
import { JsonTree } from './BodyViewer';

/** How an exchange is named in the detail: `#14`, never its raw id. */
export const ExchangeName = createContext<(id: string) => string>(id => id);

/** Lines a block shows before "show all". */
export const CLAMP_LINES = 12;

const ROLE_RULE: Record<string, string> = {
  system: 'border-l-status-warning',
  developer: 'border-l-status-warning',
  user: 'border-l-brand',
  assistant: 'border-l-status-success',
  tool: 'border-l-purple-400',
  response: 'border-l-status-success',
};
const ruleOf = (role: string, block: LlmTrafficBlock) =>
  block.kind === 'tool_result' ? 'border-l-purple-400' : (ROLE_RULE[role] ?? 'border-l-bdr');

/** About four characters a token. */
export const estimateTokens = (chars: number) => Math.round(chars / 4);

function ClampedText(props: { text: string; mono?: boolean }): JSX.Element {
  const [all, setAll] = createSignal(false);
  const lines = createMemo(() => props.text.replace(/\n+$/, '').split('\n'));
  const clamped = () => !all() && lines().length > CLAMP_LINES;
  return (
    <>
      <div
        class={`${props.mono ? 'font-mono text-[11px]' : 'text-xs'} whitespace-pre-wrap break-words text-primary`}
      >
        {clamped() ? lines().slice(0, CLAMP_LINES).join('\n') : props.text}
      </div>
      <Show when={clamped()}>
        <button
          type="button"
          class="mt-0.5 text-[10px] text-brand hover:underline"
          onClick={() => setAll(true)}
        >
          show all ({lines().length.toLocaleString()} lines)
        </button>
      </Show>
    </>
  );
}

function parseJson(text: string | undefined): unknown {
  if (!text) return {};
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
}

/** One content block with its role rule. */
export function ChatBlock(props: {
  role: string;
  block: LlmTrafficBlock;
  links?: ToolLinks | undefined;
  onOpenExchange?: ((id: string) => void) | undefined;
  /** A tool call's result, drawn under it (Conversation pairs them). */
  result?: LlmTrafficBlock | undefined;
}): JSX.Element {
  const nameOf = useContext(ExchangeName);
  const [thinkingOpen, setThinkingOpen] = createSignal(false);
  const b = () => props.block;
  const link = (id: string | undefined, label: string) => (
    <Show when={id}>
      {target => (
        <button
          type="button"
          class="ml-auto flex-none text-[10px] text-brand hover:underline"
          data-testid="tool-link"
          onClick={() => props.onOpenExchange?.(target())}
        >
          {label.replace('{id}', nameOf(target()))}
        </button>
      )}
    </Show>
  );
  const kindLabel = () => {
    switch (b().kind) {
      case 'tool_use':
        return `tool call · ${b().toolName ?? '?'}`;
      case 'tool_result':
        return `tool result${b().isError ? ' · error' : ''}`;
      case 'thinking':
        return 'thinking';
      case 'image':
        return 'image';
      case 'other':
        return 'other';
      default:
        return '';
    }
  };
  return (
    <div
      class={`border-l-2 ${ruleOf(props.role, b())} py-0.5 pl-2`}
      data-role={props.role}
      data-kind={b().kind}
    >
      <div class="flex items-center gap-2 text-[10px] text-muted">
        <span class="font-semibold uppercase tracking-wide">{props.role}</span>
        <Show when={kindLabel()}>
          <span classList={{ 'text-status-error': !!b().isError }}>{kindLabel()}</span>
        </Show>
        <Show when={b().kind === 'tool_use'}>
          {link(props.links?.resultIn.get(b().toolId ?? ''), 'result in {id} →')}
        </Show>
        <Show when={b().kind === 'tool_result'}>
          {link(props.links?.callIn.get(b().toolId ?? ''), '↖ call in {id}')}
        </Show>
      </div>
      <Show when={b().kind === 'thinking'}>
        <button
          type="button"
          class="text-[11px] text-secondary hover:text-primary"
          aria-expanded={thinkingOpen()}
          onClick={() => setThinkingOpen(v => !v)}
        >
          {thinkingOpen() ? '▾' : '▸'} ~{compactNumber(estimateTokens((b().text ?? '').length))}{' '}
          tokens of thinking
        </button>
        <Show when={thinkingOpen()}>
          <ClampedText text={b().text ?? ''} />
        </Show>
      </Show>
      <Show when={b().kind === 'tool_use'}>
        <JsonTree value={parseJson(b().input)} openTo={2} bare />
      </Show>
      <Show when={b().kind === 'text' || b().kind === 'tool_result'}>
        <ClampedText text={b().text ?? ''} mono={b().kind === 'tool_result'} />
      </Show>
      <Show when={b().kind === 'other'}>
        <ClampedText text={b().raw ?? ''} mono />
      </Show>
      <Show when={props.result}>
        {result => (
          <div class="mt-1 ml-2">
            <ChatBlock
              role="tool"
              block={result()}
              links={props.links}
              onOpenExchange={props.onOpenExchange}
            />
          </div>
        )}
      </Show>
    </div>
  );
}

function Messages(props: {
  messages: IndexedMessage[];
  links: ToolLinks | undefined;
  onOpenExchange?: ((id: string) => void) | undefined;
  pair?: boolean;
}): JSX.Element {
  // Conversation pairs a call with its result: the result is drawn under its call, not again.
  const results = createMemo(() => {
    const byId = new Map<string, LlmTrafficBlock>();
    if (!props.pair) return byId;
    for (const { message } of props.messages)
      for (const block of message.blocks)
        if (block.kind === 'tool_result' && block.toolId) byId.set(block.toolId, block);
    return byId;
  });
  const calls = createMemo(() => {
    const ids = new Set<string>();
    for (const { message } of props.messages)
      for (const block of message.blocks)
        if (block.kind === 'tool_use' && block.toolId) ids.add(block.toolId);
    return ids;
  });
  return (
    <For each={props.messages}>
      {({ message }) => (
        <For each={message.blocks}>
          {block => (
            <Show
              when={
                !(
                  props.pair &&
                  block.kind === 'tool_result' &&
                  block.toolId &&
                  calls().has(block.toolId)
                )
              }
            >
              <ChatBlock
                role={message.role}
                block={block}
                links={props.links}
                onOpenExchange={props.onOpenExchange}
                result={
                  props.pair && block.kind === 'tool_use' && block.toolId
                    ? results().get(block.toolId)
                    : undefined
                }
              />
            </Show>
          )}
        </For>
      )}
    </For>
  );
}

const SectionTitle = (props: { children: JSX.Element }) => (
  <h3 class="mt-1 mb-1 text-[10px] font-semibold uppercase tracking-wide text-muted">
    {props.children}
  </h3>
);

function ResponseBlocks(props: {
  detail: LlmTrafficExchangeDetail;
  links: ToolLinks | undefined;
  onOpenExchange?: ((id: string) => void) | undefined;
  retryOf?: string | undefined;
}): JSX.Element {
  const nameOf = useContext(ExchangeName);
  const response = () => props.detail.responseContent;
  return (
    <>
      <SectionTitle>Response</SectionTitle>
      <Show when={response()?.error}>
        {error => (
          <div
            class="border-l-2 border-l-status-error py-0.5 pl-2 text-xs text-status-error"
            data-kind="error"
          >
            error · {error()}
            <Show when={props.retryOf}>
              {next => (
                <button
                  type="button"
                  class="ml-2 text-[10px] text-brand hover:underline"
                  onClick={() => props.onOpenExchange?.(next())}
                >
                  retried as {nameOf(next())} →
                </button>
              )}
            </Show>
          </div>
        )}
      </Show>
      <Show
        when={(response()?.blocks ?? []).length > 0}
        fallback={
          <Show when={!response()?.error}>
            <p class="text-xs text-muted">
              {props.detail.response
                ? 'The response has no content blocks.'
                : 'No response was captured.'}
            </p>
          </Show>
        }
      >
        <For each={response()!.blocks}>
          {block => (
            <ChatBlock
              role="assistant"
              block={block}
              links={props.links}
              onOpenExchange={props.onOpenExchange}
            />
          )}
        </For>
      </Show>
      <Show when={response()?.stopReason}>
        {stop => <p class="mt-1 text-[10px] text-muted">stop: {stop()}</p>}
      </Show>
    </>
  );
}

/** What a body-less exchange's tabs say. */
export function noBodyReason(detail: LlmTrafficExchangeDetail): string {
  if (detail.summary.bodies === 'absent' || detail.summary.origin === 'remote-proxy')
    return 'Only the call’s metadata was recorded: traffic capture was off for this session.';
  if (detail.summary.bodies === 'omitted')
    return 'The bodies were not recorded (metadata-only capture).';
  return 'The request has no parsable body; see the Request tab.';
}

export function TurnTab(props: {
  detail: LlmTrafficExchangeDetail;
  delta: TurnDelta;
  links: ToolLinks | undefined;
  /** The exchange that retried this one, when it failed. */
  retriedAs?: string | undefined;
  onOpenExchange?: ((id: string) => void) | undefined;
  onShowDiff?: (() => void) | undefined;
}): JSX.Element {
  const nameOf = useContext(ExchangeName);
  const addedTokens = () => {
    const chars = props.delta.added.reduce(
      (sum, { message }) =>
        sum + message.blocks.reduce((n, b) => n + (b.text ?? b.input ?? b.raw ?? '').length, 0),
      0,
    );
    return estimateTokens(chars);
  };
  return (
    <div class="flex flex-col gap-1.5 p-2" data-testid="turn-tab">
      <Show
        when={props.detail.conversation}
        fallback={<p class="text-xs text-muted">{noBodyReason(props.detail)}</p>}
      >
        <Show when={props.delta.rewritten}>
          <div
            class="flex items-center gap-2 rounded border border-status-warning/40 bg-status-warning/10 px-2 py-1 text-[11px]"
            role="note"
            data-testid="turn-rewritten"
          >
            <span>
              Prompt rewritten: {rewriteReason(props.delta)}. The cache could not reuse it.
            </span>
            <Show when={props.onShowDiff}>
              <button
                type="button"
                class="ml-auto text-brand hover:underline"
                onClick={() => props.onShowDiff?.()}
              >
                Show diff
              </button>
            </Show>
          </div>
        </Show>
        <SectionTitle>
          <Show
            when={props.delta.previousId}
            fallback={<>The thread's first request ({props.delta.added.length} messages)</>}
          >
            {previous => (
              <>
                Added since{' '}
                <button
                  type="button"
                  class="font-semibold text-brand hover:underline"
                  onClick={() => props.onOpenExchange?.(previous())}
                >
                  {nameOf(previous())}
                </button>{' '}
                (~{compactNumber(addedTokens())} tokens; {props.delta.carried} earlier messages
                carried)
              </>
            )}
          </Show>
        </SectionTitle>
        <Show
          when={props.delta.added.length > 0}
          fallback={
            <p class="text-xs text-muted">Nothing new: the same messages were sent again.</p>
          }
        >
          <Messages
            messages={props.delta.added}
            links={props.links}
            onOpenExchange={props.onOpenExchange}
          />
        </Show>
      </Show>
      <ResponseBlocks
        detail={props.detail}
        links={props.links}
        onOpenExchange={props.onOpenExchange}
        retryOf={props.retriedAs}
      />
    </div>
  );
}

/** Earlier messages, collapsed in groups that expand in place. */
const GROUP = 10;

function Collapsible(props: {
  title: string;
  children: JSX.Element;
  testId?: string;
}): JSX.Element {
  const [open, setOpen] = createSignal(false);
  return (
    <section data-testid={props.testId}>
      <button
        type="button"
        class="flex w-full items-center gap-1 py-0.5 text-left text-[11px] text-secondary hover:text-primary"
        aria-expanded={open()}
        onClick={() => setOpen(v => !v)}
      >
        {open() ? '▾' : '▸'} {props.title}
      </button>
      <Show when={open()}>
        <div class="flex flex-col gap-1.5 pl-3">{props.children}</div>
      </Show>
    </section>
  );
}

const messageChars = (message: LlmTrafficMessage) =>
  message.blocks.reduce((n, b) => n + (b.text ?? b.input ?? b.raw ?? '').length, 0);

export function ConversationTab(props: {
  detail: LlmTrafficExchangeDetail;
  links: ToolLinks | undefined;
  onOpenExchange?: ((id: string) => void) | undefined;
}): JSX.Element {
  const conversation = () => props.detail.conversation as LlmTrafficConversation | undefined;
  const indexed = createMemo(() =>
    (conversation()?.messages ?? []).map((message, index) => ({ index, message })),
  );
  const recent = () => Math.min(indexed().length, 4);
  const groups = createMemo(() => {
    const earlier = indexed().slice(0, indexed().length - recent());
    const out: IndexedMessage[][] = [];
    for (let i = 0; i < earlier.length; i += GROUP) out.push(earlier.slice(i, i + GROUP));
    return out;
  });
  const systemText = () => (conversation()?.system ?? []).map(b => b.text ?? '').join('\n\n');
  return (
    <div class="flex flex-col gap-1.5 p-2" data-testid="conversation-tab">
      <Show
        when={conversation()}
        fallback={<p class="text-xs text-muted">{noBodyReason(props.detail)}</p>}
      >
        {c => (
          <>
            <Show when={c().parseError}>
              <p class="text-xs text-status-warning">
                Request not parsed: {c().parseError} (see the Request tab)
              </p>
            </Show>
            <Show when={c().system.length > 0}>
              <Collapsible
                testId="conversation-system"
                title={`System prompt · ${systemText().length.toLocaleString()} chars, ~${compactNumber(estimateTokens(systemText().length))} tokens`}
              >
                <For each={c().system}>{block => <ChatBlock role="system" block={block} />}</For>
              </Collapsible>
            </Show>
            <Show when={c().tools.length > 0}>
              <Collapsible testId="conversation-tools" title={`Tools · ${c().tools.length}`}>
                <For each={c().tools}>
                  {tool => (
                    <Collapsible title={tool.name}>
                      <p class="whitespace-pre-wrap text-[11px] text-secondary">
                        {tool.description ?? '(no description)'}
                      </p>
                    </Collapsible>
                  )}
                </For>
              </Collapsible>
            </Show>
            <For each={groups()}>
              {group => (
                <Collapsible
                  testId="conversation-earlier"
                  title={`${group.length} earlier message${group.length === 1 ? '' : 's'} (#${group[0]!.index + 1}–${group[group.length - 1]!.index + 1}), ~${compactNumber(estimateTokens(group.reduce((n, m) => n + messageChars(m.message), 0)))} tokens`}
                >
                  <Messages
                    messages={group}
                    links={props.links}
                    onOpenExchange={props.onOpenExchange}
                    pair
                  />
                </Collapsible>
              )}
            </For>
            <Messages
              messages={indexed().slice(indexed().length - recent())}
              links={props.links}
              onOpenExchange={props.onOpenExchange}
              pair
            />
          </>
        )}
      </Show>
      <ResponseBlocks
        detail={props.detail}
        links={props.links}
        onOpenExchange={props.onOpenExchange}
      />
    </div>
  );
}
