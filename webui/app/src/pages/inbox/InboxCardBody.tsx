/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An inbox card's body (specs/WebUI-PRD.md, WINBOX-AREQ2 and WINBOX-AREQ3;
 * Design-System/WebUI/inbox-page.md INBP-3, INBP-9, INBP-10, INBP-12,
 * INBP-13): the item's answerable surface, by kind, each the component the
 * task page (or the changes sidebar) uses for it, mounted as is:
 *
 * - a blocked question or a permission gate: `AgentQuestionCard`;
 * - an async feedback request, or a question the Manager reframed:
 *   `FeedbackQuestionForm` (the open-questions strip's form, with the
 *   related-options matrix and the reframed question's original);
 * - an ended turn: the agent's last message, bounded, and `InstructionsCard`;
 * - an approval request, a login request, a budget pause, a sudo or egress
 *   gate: `ApprovalRequestCard`, `LoginRequiredCard`, `BudgetPauseCard`,
 *   `SudoApprovalCard`, `DomainApprovalCard`;
 * - an AREQ approval: the changes sidebar's `AreqCard`;
 * - an interactive command: the agent's reason and the command's terminal
 *   (`TerminalPanel`), with Ctrl+C, Kill and Hand back.
 *
 * A collapsed card shows the bell list's row (`InboxItemSummary`); a card
 * whose form was sent shows one "Answered" line. While the person works in a
 * card's form (focus, or unsent input) the card is held: a read does not
 * replace it. Renders from its ViewModel only.
 */

import { Match, Show, Switch, createResource, createSignal, onMount, type JSX } from 'solid-js';
import type { InboxItem } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { AgentQuestionCard } from '@agent-harbor/webui-shared/components/task-details/cards/AgentQuestionCard';
import { ApprovalRequestCard } from '@agent-harbor/webui-shared/components/task-details/cards/ApprovalRequestCard';
import { DomainApprovalCard } from '@agent-harbor/webui-shared/components/task-details/cards/DomainApprovalCard';
import { LoginRequiredCard } from '@agent-harbor/webui-shared/components/task-details/cards/LoginRequiredCard';
import { SudoApprovalCard } from '@agent-harbor/webui-shared/components/task-details/cards/SudoApprovalCard';
import { InstructionsCard } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';
import { ApprovalRequestVM } from '@agent-harbor/webui-shared/viewmodel/approval-request-vm';
import { DomainApprovalVM } from '@agent-harbor/webui-shared/viewmodel/domain-approval-vm';
import { LoginRequestVM } from '@agent-harbor/webui-shared/viewmodel/login-request-vm';
import { SudoApprovalVM } from '@agent-harbor/webui-shared/viewmodel/sudo-approval-vm';
import {
  hasSession,
  inboxItemKey,
  inboxSessionTitle,
  type SessionInboxItem,
} from '@agent-harbor/webui-shared/viewmodel/inbox-vm';

import { AreqCard } from '../../components/changes-sidebar/AreqCard';
import { InboxItemSummary } from '../../components/inbox/InboxItemSummary';
import { ActivityFeed } from '../../components/task-details/ActivityFeed';
import { BudgetPauseCard } from '../../components/task-details/BudgetPauseCard';
import { FeedbackQuestionForm } from '../../components/task-details/OpenQuestions';
import { TerminalPanel } from '../../components/task-details/TerminalPanel';
import type { InboxCard, InboxPageVM } from './inbox-page-vm';

/** The lines of an ended turn's last message shown before **more** (INBP-3). */
const LAST_MESSAGE_LINES = 8;

/** Whether a field inside `root` holds text the person has not sent. */
const hasUnsentInput = (root: HTMLElement) =>
  [...root.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>('textarea, input')].some(
    field => field.type !== 'radio' && field.type !== 'checkbox' && field.value.trim().length > 0,
  );

/** Is the item a question the Manager reframed (TDP-AREQ26)? */
const isReframed = (item: InboxItem) => item.managerDisposition?.kind === 'reframed';

/** One card's body: its kind's form, collapsed, or answered. */
export function InboxCardBody(props: { vm: InboxPageVM; card: InboxCard }): JSX.Element {
  const vm = props.vm;
  const key = () => inboxItemKey(props.card.item);
  let box: HTMLDivElement | undefined;

  // The person works in this card: a read must not replace it (INBP-5).
  const onFocusIn = () => vm.setHeld(key(), true);
  const onFocusOut = (event: FocusEvent) => {
    if (box && event.relatedTarget instanceof Node && box.contains(event.relatedTarget)) return;
    vm.setHeld(key(), !!box && hasUnsentInput(box));
  };
  const onInput = () => {
    if (box) vm.setHeld(key(), true);
  };

  return (
    <Switch>
      <Match when={vm.isAnswered(key())}>
        <AnsweredLine vm={vm} item={props.card.item} />
      </Match>
      <Match when={!vm.isExpanded(key())}>
        <InboxItemSummary item={props.card.item} serverNowMs={vm.serverNow()} />
      </Match>
      <Match when={true}>
        <div
          ref={box}
          class="flex min-w-0 flex-col gap-2"
          data-testid="inbox-card-body"
          data-card-body=""
          data-kind={props.card.item.kind}
          onFocusIn={onFocusIn}
          onFocusOut={onFocusOut}
          onInput={onInput}
          // A click inside the form is the form's, not the card's selection.
          onClick={event => event.stopPropagation()}
        >
          <Show when={props.card.item.managerDisposition?.reason}>
            {reason => (
              <p class="text-xs text-secondary" dir="auto" data-testid="inbox-card-manager-note">
                {reason()}
              </p>
            )}
          </Show>
          <KindBody vm={vm} card={props.card} />
        </div>
      </Match>
    </Switch>
  );
}

/** "Answered" (and Undo while the answer can be withdrawn), until the next read (INBP-10). */
function AnsweredLine(props: { vm: InboxPageVM; item: InboxItem }): JSX.Element {
  const withdraw = () => props.vm.cardServices.withdrawAnswer;
  const [undoing, setUndoing] = createSignal(false);
  return (
    <p class="flex items-center gap-2 text-xs text-secondary" data-testid="inbox-card-answered">
      <span>{format(t`Answered`)}</span>
      <Show when={hasSession(props.item) && withdraw()}>
        {undo => (
          <>
            <span aria-hidden="true">·</span>
            <button
              type="button"
              class="rounded text-xs text-secondary transition-colors hover:text-brand focus-ring disabled:opacity-50"
              disabled={undoing()}
              data-testid="inbox-card-undo"
              onClick={async event => {
                event.stopPropagation();
                setUndoing(true);
                try {
                  if (hasSession(props.item)) await undo()(props.item);
                  props.vm.unmarkAnswered(inboxItemKey(props.item));
                } finally {
                  setUndoing(false);
                }
              }}
            >
              {format(t`Undo`)}
            </button>
          </>
        )}
      </Show>
    </p>
  );
}

/**
 * The kind's own form: a session's item's ({@link SessionKindBody}), or what
 * an item no session raised shows ({@link SessionlessBody}).
 */
function KindBody(props: { vm: InboxPageVM; card: InboxCard }): JSX.Element {
  const sessionItem = () => (hasSession(props.card.item) ? props.card.item : undefined);
  return (
    <Show when={sessionItem()} fallback={<SessionlessBody vm={props.vm} item={props.card.item} />}>
      {item => <SessionKindBody vm={props.vm} item={item()} />}
    </Show>
  );
}

/**
 * An item no session raised. A note (specs/Inbox-Prioritization.md § Inbox
 * Items, `unreviewed_note`) is not answered here: only the user reviews it,
 * on the Notes page, so the card links there, with where and when it was
 * captured.
 */
function SessionlessBody(props: { vm: InboxPageVM; item: InboxItem }): JSX.Element {
  return (
    <>
      <InboxItemSummary item={props.item} serverNowMs={props.vm.serverNow()} />
      <Show when={props.item.kind === 'unreviewed_note' && props.item.note}>
        {note => (
          <p class="flex flex-wrap items-center gap-2 ps-7 text-xs text-secondary">
            <span data-testid="inbox-card-note-surface">{note().surface}</span>
            <a
              class="btn btn-ghost btn-sm focus-ring"
              href={props.vm.itemHref(props.item)}
              data-testid="inbox-card-open-note"
              onClick={event => {
                if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey) return;
                event.preventDefault();
                props.vm.openSession(props.item);
              }}
            >
              {format(t`Review the note`)}
            </a>
          </p>
        )}
      </Show>
    </>
  );
}

/** The form of a session's item, by its kind. */
function SessionKindBody(props: { vm: InboxPageVM; item: SessionInboxItem }): JSX.Element {
  const vm = props.vm;
  const item = () => props.item;
  const services = vm.cardServices;
  const done = () => vm.markAnswered(inboxItemKey(item()));
  const summary = () => <InboxItemSummary item={item()} serverNowMs={vm.serverNow()} />;

  return (
    <Switch fallback={summary()}>
      <Match
        when={
          (item().kind === 'async_feedback' || isReframed(item())) &&
          services.feedbackFor &&
          services.respondToFeedback
        }
      >
        <FeedbackBody vm={vm} item={item()} onDone={done} fallback={summary()} />
      </Match>
      <Match
        when={
          (item().kind === 'blocked_question' || item().kind === 'permission_gate') &&
          services.questionFor &&
          services.answerQuestion
        }
      >
        <QuestionBody vm={vm} item={item()} onDone={done} fallback={summary()} />
      </Match>
      <Match when={item().kind === 'ended_turn' && services.reply}>
        <EndedTurnBody vm={vm} item={item()} onDone={done} />
      </Match>
      <Match when={item().kind === 'budget_approval_required' && item().budget && vm.approveBudget}>
        {approve => (
          <BudgetPauseCard
            compact
            sessionId={item().session.id}
            item={item()}
            serverNowMs={vm.serverNow()}
            approve={async request => {
              const response = await approve()(item().session.id, request);
              done();
              return response;
            }}
            onStale={() => void vm.refresh()}
          />
        )}
      </Match>
      <Match when={item().kind === 'approval_request' && services.approvalRequestsFor}>
        {fetch => <ApprovalBody vm={vm} item={item()} fetch={fetch()} onDone={done} />}
      </Match>
      <Match when={item().kind === 'login_request' && services.loginRequestsFor}>
        {fetch => <LoginBody item={item()} fetch={fetch()} onDone={done} />}
      </Match>
      <Match when={item().kind === 'security_approval' && item().security}>
        {security => <SecurityBody vm={vm} item={item()} gate={security().gate} onDone={done} />}
      </Match>
      <Match when={item().kind === 'areq_approval' && services.areqFor}>
        {fetch => <AreqBody vm={vm} item={item()} fetch={fetch()} onDone={done} />}
      </Match>
      <Match when={item().kind === 'interactive_command' && item().command}>
        <CommandBody vm={vm} item={item()} onDone={done} />
      </Match>
    </Switch>
  );
}

/** Reads once per wait (the item's `id`), so a refresh of the same wait reads nothing. */
function useOnce<T>(item: SessionInboxItem, read: (item: SessionInboxItem) => Promise<T>) {
  const [data] = createResource(
    () => item.id,
    async () => {
      try {
        return { value: await read(item) };
      } catch (error) {
        return { error: error instanceof Error ? error.message : String(error) };
      }
    },
  );
  return data;
}

function Loading(): JSX.Element {
  return (
    <p class="text-xs text-muted" aria-busy="true">
      {format(t`Loading…`)}
    </p>
  );
}

function ReadFailed(props: { error: string }): JSX.Element {
  return (
    <p class="text-xs text-status-error-text" role="alert">
      {(() => {
        const reason = props.error;
        return format(
          t({
            comment: "reason is why a card's form could not be read",
          })`Could not be read: ${reason}`,
        );
      })()}
    </p>
  );
}

function QuestionBody(props: {
  vm: InboxPageVM;
  item: SessionInboxItem;
  onDone: () => void;
  fallback: JSX.Element;
}): JSX.Element {
  const services = props.vm.cardServices;
  const question = useOnce(props.item, services.questionFor!);
  return (
    <Show when={question()} fallback={<Loading />}>
      {read => (
        <Show
          when={read().value}
          fallback={read().error ? <ReadFailed error={read().error!} /> : props.fallback}
        >
          {q => (
            <AgentQuestionCard
              request={q().request}
              kind={q().kind}
              prompt={q().prompt}
              {...(q().options ? { options: q().options! } : {})}
              timestamp={q().timestamp}
              onSubmit={async answer => {
                await services.answerQuestion!(props.item, q().request, answer);
                props.onDone();
              }}
            />
          )}
        </Show>
      )}
    </Show>
  );
}

function FeedbackBody(props: {
  vm: InboxPageVM;
  item: SessionInboxItem;
  onDone: () => void;
  fallback: JSX.Element;
}): JSX.Element {
  const services = props.vm.cardServices;
  const feedback = useOnce(props.item, services.feedbackFor!);
  const [error, setError] = createSignal<{ id: string; message: string } | null>(null);
  return (
    <Show when={feedback()} fallback={<Loading />}>
      {read => (
        <Show
          when={read().value}
          fallback={read().error ? <ReadFailed error={read().error!} /> : props.fallback}
        >
          {request => (
            <FeedbackQuestionForm
              item={request}
              questions={[request()]}
              asker={() => inboxSessionTitle(props.item.session)}
              error={error()}
              {...(props.item.question && isReframed(props.item)
                ? { originalText: () => props.item.question }
                : {})}
              respond={async (feedbackId, response) => {
                try {
                  await services.respondToFeedback!(props.item, feedbackId, response);
                  setError(null);
                  props.onDone();
                } catch (cause) {
                  setError({
                    id: feedbackId,
                    message: cause instanceof Error ? cause.message : String(cause),
                  });
                }
              }}
            />
          )}
        </Show>
      )}
    </Show>
  );
}

function EndedTurnBody(props: {
  vm: InboxPageVM;
  item: SessionInboxItem;
  onDone: () => void;
}): JSX.Element {
  const services = props.vm.cardServices;
  const message = services.lastMessage
    ? useOnce(props.item, services.lastMessage)
    : () => undefined;
  const [more, setMore] = createSignal(false);
  const [sending, setSending] = createSignal(false);
  const [failed, setFailed] = createSignal<string | null>(null);
  const text = () => message()?.value;
  const long = () => (text()?.split('\n').length ?? 0) > LAST_MESSAGE_LINES;
  return (
    <div class="flex flex-col gap-2">
      <Show when={text()}>
        {body => (
          <div class="flex flex-col items-start gap-1">
            <p
              class={`whitespace-pre-wrap text-sm text-primary [overflow-wrap:anywhere] ${
                more() ? '' : 'line-clamp-[8]'
              }`}
              dir="auto"
              data-testid="inbox-card-last-message"
            >
              {body()}
            </p>
            <Show when={long()}>
              <button
                type="button"
                class="rounded text-xs text-secondary transition-colors hover:text-brand focus-ring"
                onClick={() => setMore(v => !v)}
              >
                {more()
                  ? format(t({ ctx: 'show less of a message' })`less`)
                  : format(t({ ctx: 'show more of a message' })`more`)}
              </button>
            </Show>
          </div>
        )}
      </Show>
      <InstructionsCard
        placeholder={(() => {
          const session = inboxSessionTitle(props.item.session);
          return format(t({ comment: 'session is the title of a session' })`Reply to ${session}`);
        })()}
        submissionState={sending() ? 'submitting' : 'idle'}
        {...(failed() ? { validationErrors: [failed()!] } : {})}
        onSubmit={text => {
          setSending(true);
          setFailed(null);
          void services.reply!(props.item, text).then(
            () => {
              setSending(false);
              props.onDone();
            },
            (cause: unknown) => {
              setSending(false);
              setFailed(cause instanceof Error ? cause.message : String(cause));
            },
          );
        }}
      />
    </div>
  );
}

function ApprovalBody(props: {
  vm: InboxPageVM;
  item: SessionInboxItem;
  fetch: (item: SessionInboxItem) => Promise<import('@agent-harbor/rest-client').ApprovalRequest[]>;
  onDone: () => void;
}): JSX.Element {
  const requests = useOnce(props.item, props.fetch);
  const decide = props.vm.cardServices.decideApprovalRequest;
  return (
    <Show when={requests()} fallback={<Loading />}>
      {read => (
        <Show
          when={read().value}
          fallback={<ReadFailed error={read().error ?? format(t`no request`)} />}
        >
          {list => (
            <ApprovalRequestCard
              vm={
                new ApprovalRequestVM({
                  initialRequests: list(),
                  ...(decide ? { decideRequest: decide } : {}),
                })
              }
              onResolved={() => props.onDone()}
            />
          )}
        </Show>
      )}
    </Show>
  );
}

function LoginBody(props: {
  item: SessionInboxItem;
  fetch: (item: SessionInboxItem) => Promise<import('@agent-harbor/rest-client').LoginRequest[]>;
  onDone: () => void;
}): JSX.Element {
  const requests = useOnce(props.item, props.fetch);
  return (
    <Show when={requests()} fallback={<Loading />}>
      {read => (
        <Show
          when={read().value}
          fallback={<ReadFailed error={read().error ?? format(t`no request`)} />}
        >
          {list => (
            <LoginRequiredCard
              vm={new LoginRequestVM({ initialRequests: list() })}
              onResolved={() => props.onDone()}
            />
          )}
        </Show>
      )}
    </Show>
  );
}

function SecurityBody(props: {
  vm: InboxPageVM;
  item: SessionInboxItem;
  gate: 'sudo' | 'egress';
  onDone: () => void;
}): JSX.Element {
  const services = props.vm.cardServices;
  const sessionId = props.item.session.id;
  return (
    <Switch fallback={<InboxItemSummary item={props.item} serverNowMs={props.vm.serverNow()} />}>
      <Match when={props.gate === 'sudo' && services.sudoApprovalsFor}>
        {fetch => {
          const approvals = useOnce(props.item, fetch());
          return (
            <Show when={approvals()?.value}>
              {list => (
                <SudoApprovalCard
                  vm={
                    new SudoApprovalVM({
                      sessionId,
                      initialApprovals: list(),
                      ...(services.resolveSudoApproval
                        ? { resolveApproval: services.resolveSudoApproval }
                        : {}),
                    })
                  }
                  onResolved={() => props.onDone()}
                />
              )}
            </Show>
          );
        }}
      </Match>
      <Match when={props.gate === 'egress' && services.domainApprovalsFor}>
        {fetch => {
          const approvals = useOnce(props.item, fetch());
          return (
            <Show when={approvals()?.value}>
              {list => (
                <DomainApprovalCard
                  vm={
                    new DomainApprovalVM({
                      sessionId,
                      initialApprovals: list(),
                      ...(services.resolveDomainApproval
                        ? { resolveApproval: services.resolveDomainApproval }
                        : {}),
                    })
                  }
                  onResolved={() => props.onDone()}
                />
              )}
            </Show>
          );
        }}
      </Match>
    </Switch>
  );
}

function AreqBody(props: {
  vm: InboxPageVM;
  item: SessionInboxItem;
  fetch: (
    item: SessionInboxItem,
  ) => Promise<import('../../components/changes-sidebar/changes-api').Areq | undefined>;
  onDone: () => void;
}): JSX.Element {
  const areq = useOnce(props.item, props.fetch);
  return (
    <Show when={areq()} fallback={<Loading />}>
      {read => (
        <Show
          when={read().value}
          fallback={<ReadFailed error={read().error ?? format(t`no AREQ`)} />}
        >
          {value => (
            <AreqCard
              areq={value()}
              api={props.vm.changes}
              initialExpanded
              onChanged={async () => props.onDone()}
              onOpenSession={id => props.vm.openSessionId(id)}
            />
          )}
        </Show>
      )}
    </Show>
  );
}

/** The command's terminal, interactive, bounded (INBP-12; AAH-AREQ5). */
function CommandBody(props: {
  vm: InboxPageVM;
  item: SessionInboxItem;
  onDone: () => void;
}): JSX.Element {
  const services = props.vm.cardServices;
  const command = () => props.item.command!;
  const terminal = () => services.commandTerminal?.(props.item);
  const [busy, setBusy] = createSignal(false);
  const act = (run: ((item: SessionInboxItem) => Promise<void>) | undefined, finish: boolean) =>
    run
      ? async () => {
          setBusy(true);
          try {
            await run(props.item);
            if (finish) props.onDone();
          } finally {
            setBusy(false);
          }
        }
      : undefined;
  const interrupt = act(services.interruptCommand, false);
  const kill = act(services.killCommand, true);
  const handBack = act(services.handBackCommand, true);
  return (
    <div class="flex flex-col gap-2" data-testid="inbox-card-command">
      <p class="text-sm text-primary" dir="auto" data-testid="inbox-card-command-reason">
        {command().reason}
      </p>
      <code
        class="truncate font-mono text-xs text-secondary"
        dir="ltr"
        title={command().commandLine}
      >
        $ {command().commandLine}
      </code>
      <Show
        when={terminal()}
        fallback={
          <pre
            class="max-h-48 overflow-auto rounded-md bg-surface-section p-2 font-mono text-xs text-primary"
            dir="ltr"
          >
            {command().lastOutput.join('\n')}
          </pre>
        }
      >
        {pty => (
          <div class="h-64 overflow-hidden rounded-md" data-testid="inbox-card-terminal">
            <TerminalPanel
              sessionId={props.item.session.id}
              wsUrl={pty().wsUrl}
              initialRows={12}
              {...(pty().createSocket ? { createSocket: pty().createSocket! } : {})}
              class="h-full"
            />
          </div>
        )}
      </Show>
      <div class="flex flex-wrap items-center gap-2">
        <Show when={interrupt}>
          {run => (
            <button
              type="button"
              class="btn btn-secondary btn-sm focus-ring"
              disabled={busy()}
              onClick={() => void run()()}
            >
              {format(
                t({ comment: 'Ctrl+C is a key combination and stays as it is' })`Send Ctrl+C`,
              )}
            </button>
          )}
        </Show>
        <Show when={kill}>
          {run => (
            <button
              type="button"
              class="btn btn-secondary btn-sm focus-ring"
              disabled={busy()}
              onClick={() => void run()()}
            >
              {format(t({ ctx: 'kill a command' })`Kill`)}
            </button>
          )}
        </Show>
        <Show when={handBack}>
          {run => (
            <button
              type="button"
              class="btn btn-ghost btn-sm focus-ring"
              disabled={busy()}
              onClick={() => void run()()}
            >
              {format(t`Hand back to the agent`)}
            </button>
          )}
        </Show>
      </div>
    </div>
  );
}

/**
 * The session's latest activity under the card (WINBOX-AREQ3, INBP-13): the
 * task page's activity feed, read-only, scrolled to the end, read only when
 * opened. Escape closes it.
 */
export function InboxPeek(props: { vm: InboxPageVM; item: SessionInboxItem }): JSX.Element {
  const read = props.vm.cardServices.sessionEvents;
  const [events] = createResource(
    () => props.item.session.id,
    async sessionId => (read ? await read(sessionId) : []),
  );
  let box: HTMLDivElement | undefined;
  onMount(() => box?.focus({ preventScroll: true }));
  const toEnd = () => {
    if (box) box.scrollTop = box.scrollHeight;
  };
  return (
    <div
      ref={box}
      class="h-[max(320px,40vh)] overflow-y-auto rounded-md bg-surface-page focus-ring"
      tabindex="0"
      role="region"
      aria-label={(() => {
        const session = inboxSessionTitle(props.item.session);
        return format(
          t({ comment: 'session is the title of a session' })`Latest activity of ${session}`,
        );
      })()}
      data-testid="inbox-card-peek"
      onClick={event => event.stopPropagation()}
      onKeyDown={event => {
        if (event.key === 'Escape') {
          event.preventDefault();
          event.stopPropagation();
          props.vm.closePeek();
        }
      }}
    >
      <Show when={events()} fallback={<Loading />}>
        {list => {
          requestAnimationFrame(toEnd);
          return (
            <ActivityFeed
              sessionId={props.item.session.id}
              agentName={props.item.session.agent}
              sessionStatus={props.item.session.status}
              initialEvents={list()}
              {...(props.vm.cardServices.subscribeToSessionEvents
                ? { subscribeToSessionEvents: props.vm.cardServices.subscribeToSessionEvents }
                : {})}
              readOnly
              spacing="tight"
            />
          );
        }}
      </Show>
    </div>
  );
}
