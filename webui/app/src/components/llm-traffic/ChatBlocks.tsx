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

import { format, t, tn, type Msg } from '@agent-harbor/webui-shared/l10n';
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
import { compactNumber, formatCost } from '~/viewmodel/llm-traffic-table';
import {
  cachedPrefix,
  cachedPrefixLabel,
  rebilledTokens,
  type CachedPrefix,
} from '~/viewmodel/llm-traffic-cache';
import { JsonTree } from './BodyViewer';

/** How an exchange is named in the detail: `#14`, never its raw id. */
export const ExchangeName = createContext<(id: string) => string>(id => id);

/** Lines a block shows before "show all". */
export const CLAMP_LINES = 12;

/** The role label's colour: the role is told by its label, not a rule on the start edge
 * (Design-System.md, the rule against accent bars on the left edge). */
const ROLE_TONE: Record<string, string> = {
  system: 'text-status-warning-text',
  developer: 'text-status-warning-text',
  user: 'text-brand',
  assistant: 'text-status-success-text',
  tool: 'text-cmd-op',
  response: 'text-status-success-text',
};
const toneOf = (role: string, block: LlmTrafficBlock) =>
  block.kind === 'tool_result' ? 'text-cmd-op' : (ROLE_TONE[role] ?? 'text-secondary');

/** About four characters a token. */
export const estimateTokens = (chars: number) => Math.round(chars / 4);

// ---------------------------------------------------------------------------
// Words. Counts arrive formatted (compact or grouped) unless a plural needs the number.
// ---------------------------------------------------------------------------

function showAllText(lines: string): string {
  return format(t({ comment: 'lines is a line count' })`show all (${lines} lines)`);
}

const resultInLabel = (name: string): Msg =>
  t({ comment: 'name is an exchange such as #4' })`result in ${name} →`;
const callInLabel = (name: string): Msg =>
  t({ comment: 'name is an exchange such as #4' })`↖ call in ${name}`;

function thinkingText(tokens: string): string {
  return format(
    t({ comment: 'tokens is an estimated token count' })`~${tokens} tokens of thinking`,
  );
}

function responseErrorText(error: string): string {
  return format(t({ comment: 'error is the provider error' })`error · ${error}`);
}

function retriedAsText(name: string): string {
  return format(t({ comment: 'name is an exchange such as #4' })`retried as ${name} →`);
}

function stopText(reason: string): string {
  // The stop reason (`end_turn`, `max_tokens`) is the provider's identifier.
  return format(
    t({ comment: 'reason is the provider stop reason, such as end_turn' })`stop: ${reason}`,
  );
}

/** The banner of a rewritten prompt: why, and what the cache miss billed. */
function rewrittenText(
  reason: string,
  rebilled: number | undefined,
  cost: string | undefined,
): string {
  if (!rebilled)
    return format(
      t({
        comment: 'reason explains the rewrite',
      })`Prompt rewritten: ${reason}. The cache could not reuse it.`,
    );
  const tokens = compactNumber(rebilled);
  return cost === undefined
    ? format(
        t({
          comment: 'reason explains the rewrite; tokens is a compact count',
        })`Prompt rewritten: ${reason}. The cache could not reuse it: ${tokens} prompt tokens were billed uncached.`,
      )
    : format(
        t({
          comment: 'reason explains the rewrite; tokens is a compact count; cost a dollar amount',
        })`Prompt rewritten: ${reason}. The cache could not reuse it: ${tokens} prompt tokens were billed uncached (${cost}).`,
      );
}

function firstRequestText(count: number): string {
  return format(
    tn(
      "The thread's first request ({$count} message)",
      "The thread's first request ({$count} messages)",
      {
        count,
      },
    ),
  );
}

function addedSinceDetailText(tokens: string, count: number): string {
  return format(
    tn(
      '(~{$tokens} tokens; {$count} earlier message carried)',
      '(~{$tokens} tokens; {$count} earlier messages carried)',
      { count, tokens },
    ),
  );
}

function cachedDividerTitle(prefix: CachedPrefix): string {
  if (!prefix.atBreakpoint) {
    const tokens = compactNumber(prefix.tokens);
    return format(
      t({
        comment: 'tokens is a compact count',
      })`The provider served the leading ${tokens} prompt tokens from its cache; where they end is estimated from the messages' sizes.`,
    );
  }
  if (!prefix.written)
    return format(
      t`The provider served the prompt up to this cache_control breakpoint from its cache.`,
    );
  const tokens = compactNumber(prefix.written);
  return format(
    t({
      comment: 'cache_control is the API field name; tokens is a compact count',
    })`The provider served the prompt up to this cache_control breakpoint from its cache; it wrote ${tokens} tokens after it.`,
  );
}

function notParsedText(error: string): string {
  return format(
    t({ comment: 'error is the parser error' })`Request not parsed: ${error} (see the Request tab)`,
  );
}

function systemPromptTitle(chars: string, tokens: string): string {
  return format(
    t({
      comment: 'chars and tokens are counts',
    })`System prompt · ${chars} chars, ~${tokens} tokens`,
  );
}

function toolsTitle(count: number): string {
  return format(t({ comment: 'count is the number of tools' })`Tools · ${count}`);
}

function earlierMessagesTitle(count: number, first: number, last: number, tokens: string): string {
  return format(
    tn(
      '{$count} earlier message (#{$first}–{$last}), ~{$tokens} tokens',
      '{$count} earlier messages (#{$first}–{$last}), ~{$tokens} tokens',
      { count, first, last, tokens },
    ),
  );
}

function ClampedText(props: { text: string; mono?: boolean }): JSX.Element {
  const [all, setAll] = createSignal(false);
  const lines = createMemo(() => props.text.replace(/\n+$/, '').split('\n'));
  const clamped = () => !all() && lines().length > CLAMP_LINES;
  return (
    <>
      {/* Payload text as captured: code-like blocks left to right, prose in its own direction. */}
      <div
        class={`${props.mono ? 'font-mono text-[11px]' : 'max-w-[75ch] text-xs'} whitespace-pre-wrap break-words text-primary`}
        dir={props.mono ? 'ltr' : 'auto'}
      >
        {clamped() ? lines().slice(0, CLAMP_LINES).join('\n') : props.text}
      </div>
      <Show when={clamped()}>
        <button
          type="button"
          class="mt-0.5 text-[11px] text-brand hover:underline"
          onClick={() => setAll(true)}
        >
          {showAllText(lines().length.toLocaleString())}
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
  const link = (id: string | undefined, label: (name: string) => Msg) => (
    <Show when={id}>
      {target => (
        <button
          type="button"
          class="ms-auto flex-none text-[11px] text-brand hover:underline"
          data-testid="tool-link"
          onClick={() => props.onOpenExchange?.(target())}
        >
          {format(label(nameOf(target())))}
        </button>
      )}
    </Show>
  );
  const kindLabel = (): string => {
    switch (b().kind) {
      case 'tool_use': {
        // The tool's name is the payload's.
        const tool = b().toolName ?? '?';
        return format(
          t({ comment: 'tool is the tool name from the request' })`tool call · ${tool}`,
        );
      }
      case 'tool_result':
        return b().isError ? format(t`tool result · error`) : format(t`tool result`);
      case 'thinking':
        return format(t({ ctx: 'content block kind' })`thinking`);
      case 'image':
        return format(t({ ctx: 'content block kind' })`image`);
      case 'other':
        return format(t({ ctx: 'content block kind' })`other`);
      default:
        return '';
    }
  };
  return (
    <div class="py-0.5" data-role={props.role} data-kind={b().kind}>
      <div class="flex items-center gap-2 text-[11px] text-secondary">
        {/* The role as the provider's API names it (user, assistant, tool): data. */}
        <span class={`font-semibold uppercase tracking-wide ${toneOf(props.role, b())}`} dir="ltr">
          {props.role}
        </span>
        <Show when={kindLabel()}>
          <span classList={{ 'text-status-error-text': !!b().isError }}>{kindLabel()}</span>
        </Show>
        <Show when={b().kind === 'tool_use'}>
          {link(props.links?.resultIn.get(b().toolId ?? ''), resultInLabel)}
        </Show>
        <Show when={b().kind === 'tool_result'}>
          {link(props.links?.callIn.get(b().toolId ?? ''), callInLabel)}
        </Show>
      </div>
      <Show when={b().kind === 'thinking'}>
        <button
          type="button"
          class="text-[11px] text-secondary hover:text-primary"
          aria-expanded={thinkingOpen()}
          onClick={() => setThinkingOpen(v => !v)}
        >
          {thinkingOpen() ? '▾' : '▸'}{' '}
          {thinkingText(compactNumber(estimateTokens((b().text ?? '').length)))}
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
          <div class="mt-1 ms-2">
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
  <h3 class="mt-1 mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted">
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
      <SectionTitle>{format(t({ ctx: 'traffic heading' })`Response`)}</SectionTitle>
      <Show when={response()?.error}>
        {error => (
          <div
            class="rounded bg-status-error-bg px-2 py-1 text-xs text-status-error-text"
            data-kind="error"
          >
            <span dir="auto">{responseErrorText(error())}</span>
            <Show when={props.retryOf}>
              {next => (
                <button
                  type="button"
                  class="ms-2 text-[11px] text-brand hover:underline"
                  onClick={() => props.onOpenExchange?.(next())}
                >
                  {retriedAsText(nameOf(next()))}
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
                ? format(t`The response has no content blocks.`)
                : format(t`No response was captured.`)}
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
        {stop => <p class="mt-1 text-[11px] text-muted">{stopText(stop())}</p>}
      </Show>
    </>
  );
}

/** What a body-less exchange's tabs say. */
export function noBodyReason(detail: LlmTrafficExchangeDetail): string {
  if (detail.summary.bodies === 'absent' || detail.summary.origin === 'remote-proxy')
    return format(
      t`Only the call’s metadata was recorded: traffic capture was off for this session.`,
    );
  if (detail.summary.bodies === 'omitted')
    return format(t`The bodies were not recorded (metadata-only capture).`);
  return format(t`The request has no parsable body; see the Request tab.`);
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
            <span data-testid={rebilledTokens(props.detail.summary) ? 'turn-rebilled' : undefined}>
              {rewrittenText(
                rewriteReason(props.delta),
                rebilledTokens(props.detail.summary),
                props.detail.summary.costBreakdown
                  ? formatCost(
                      props.detail.summary.costBreakdown.uncachedInput.usd +
                        props.detail.summary.costBreakdown.cacheWrite.usd,
                    )
                  : undefined,
              )}
            </span>
            <Show when={props.onShowDiff}>
              <button
                type="button"
                class="btn btn-ghost btn-sm ms-auto -my-0.5 text-brand"
                onClick={() => props.onShowDiff?.()}
              >
                {format(t`Show diff`)}
              </button>
            </Show>
          </div>
        </Show>
        <SectionTitle>
          <Show
            when={props.delta.previousId}
            fallback={<>{firstRequestText(props.delta.added.length)}</>}
          >
            {previous => (
              <>
                {/* The exchange is a link inside the sentence: two messages around it. */}
                {format(
                  t({
                    comment: 'followed by a link to an earlier exchange, such as #2',
                  })`Added since`,
                )}{' '}
                <button
                  type="button"
                  class="font-semibold text-brand hover:underline"
                  onClick={() => props.onOpenExchange?.(previous())}
                >
                  {nameOf(previous())}
                </button>{' '}
                {addedSinceDetailText(compactNumber(addedTokens()), props.delta.carried)}
              </>
            )}
          </Show>
        </SectionTitle>
        <Show
          when={props.delta.added.length > 0}
          fallback={
            <p class="text-xs text-muted">
              {format(t`Nothing new: the same messages were sent again.`)}
            </p>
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
        class="flex w-full items-center gap-1 py-0.5 text-start text-[11px] text-secondary hover:text-primary"
        aria-expanded={open()}
        onClick={() => setOpen(v => !v)}
      >
        {open() ? '▾' : '▸'} {props.title}
      </button>
      <Show when={open()}>
        <div class="flex flex-col gap-1.5 ps-3">{props.children}</div>
      </Show>
    </section>
  );
}

const messageChars = (message: LlmTrafficMessage) =>
  message.blocks.reduce((n, b) => n + (b.text ?? b.input ?? b.raw ?? '').length, 0);

/** The cached prefix: a faint brand tint (not a rule on the start edge), its divider
 * lines in the brand at 45%. */
const CACHED_RAIL: JSX.CSSProperties = {
  'background-color': 'color-mix(in oklab, var(--brand-primary) 6%, transparent)',
};
const CACHED_LINE = 'color-mix(in oklab, var(--brand-primary) 45%, transparent)';

/** `— cached above (12.3k tokens) —`: where the provider's cache stopped matching. */
function CachedDivider(props: { prefix: CachedPrefix }): JSX.Element {
  return (
    <div
      class="flex items-center gap-2 text-[11px] text-muted"
      role="separator"
      aria-label={cachedPrefixLabel(props.prefix)}
      title={cachedDividerTitle(props.prefix)}
      data-testid="conversation-cached-divider"
    >
      <span class="h-px flex-1" style={{ 'background-color': CACHED_LINE }} />
      <span>{cachedPrefixLabel(props.prefix)}</span>
      <span class="h-px flex-1" style={{ 'background-color': CACHED_LINE }} />
    </div>
  );
}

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
  // Where the provider's cache stopped matching (LTV-AREQ10): the messages
  // before it sit on a faint brand tint, a divider marks the stop.
  const prefix = createMemo(() => cachedPrefix(props.detail));
  /**
   * The messages in chunks: the earlier ones in collapsed groups, the last
   * few open; no chunk straddles the cached prefix's end.
   */
  const chunks = createMemo(() => {
    const all = indexed();
    const stop = prefix()?.messages ?? -1;
    const open = all.length - recent();
    const out: { messages: IndexedMessage[]; collapsed: boolean; cached: boolean }[] = [];
    let current: IndexedMessage[] = [];
    const flush = (collapsed: boolean) => {
      if (current.length)
        out.push({ messages: current, collapsed, cached: current[0]!.index < stop });
      current = [];
    };
    for (const item of all) {
      const collapsed = item.index < open;
      if (
        current.length &&
        (item.index === stop || item.index === open || (collapsed && current.length >= GROUP))
      )
        flush(current[0]!.index < open);
      current.push(item);
    }
    flush((current[0]?.index ?? 0) < open);
    return out;
  });
  /** The divider goes before this chunk (`chunks().length`: after the last). */
  const dividerAt = () => {
    const stop = prefix()?.messages;
    if (stop === undefined) return -1;
    const at = chunks().findIndex(chunk => chunk.messages[0]!.index >= stop);
    return at < 0 ? chunks().length : at;
  };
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
              <p class="text-xs text-status-warning-text">{notParsedText(c().parseError ?? '')}</p>
            </Show>
            <Show when={c().system.length > 0}>
              <Collapsible
                testId="conversation-system"
                title={systemPromptTitle(
                  systemText().length.toLocaleString(),
                  compactNumber(estimateTokens(systemText().length)),
                )}
              >
                <For each={c().system}>{block => <ChatBlock role="system" block={block} />}</For>
              </Collapsible>
            </Show>
            <Show when={c().tools.length > 0}>
              <Collapsible testId="conversation-tools" title={toolsTitle(c().tools.length)}>
                <For each={c().tools}>
                  {tool => (
                    <Collapsible title={tool.name}>
                      <p class="whitespace-pre-wrap text-[11px] text-secondary" dir="auto">
                        {tool.description ?? format(t`(no description)`)}
                      </p>
                    </Collapsible>
                  )}
                </For>
              </Collapsible>
            </Show>
            <For each={chunks()}>
              {(chunk, index) => (
                <>
                  <Show when={index() === dividerAt()}>
                    <CachedDivider prefix={prefix()!} />
                  </Show>
                  <div
                    class="flex flex-col gap-1.5"
                    classList={{ 'rounded p-1.5': chunk.cached }}
                    style={chunk.cached ? CACHED_RAIL : {}}
                    data-cached={chunk.cached ? 'true' : undefined}
                  >
                    <Show
                      when={chunk.collapsed}
                      fallback={
                        <Messages
                          messages={chunk.messages}
                          links={props.links}
                          onOpenExchange={props.onOpenExchange}
                          pair
                        />
                      }
                    >
                      <Collapsible
                        testId="conversation-earlier"
                        title={earlierMessagesTitle(
                          chunk.messages.length,
                          chunk.messages[0]!.index + 1,
                          chunk.messages[chunk.messages.length - 1]!.index + 1,
                          compactNumber(
                            estimateTokens(
                              chunk.messages.reduce((n, m) => n + messageChars(m.message), 0),
                            ),
                          ),
                        )}
                      >
                        <Messages
                          messages={chunk.messages}
                          links={props.links}
                          onOpenExchange={props.onOpenExchange}
                          pair
                        />
                      </Collapsible>
                    </Show>
                  </div>
                </>
              )}
            </For>
            <Show when={dividerAt() === chunks().length}>
              <CachedDivider prefix={prefix()!} />
            </Show>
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
