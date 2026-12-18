/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The open questions (feedback requests) at the very top of a centre column,
 * one row each; an opened row grows in place into the question's form
 * (TDP-AREQ22; FB-1..FB-8). One definition for the task page (the focused
 * session's questions) and the home page (a Manager conversation's, FB-8), so
 * the two read the same (WHOME-AREQ7).
 *
 * A Manager's work on a question shows on it (TDP-AREQ26; FM-AREQ55): what
 * the Manager did as one chip on the row, "Manager composing" with its Stop
 * while a fork composes a reframed question, a passed-on item's note above
 * the agent's question with **Send draft** when it has a proposal, and, in a
 * reframed question's form, the original question and the asking session.
 */

import { Show, untrack, type JSX } from 'solid-js';
import type { FeedbackResponseItem } from '@agent-harbor/rest-client';
import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { linkDescription, type DescriptionLinkResolver } from '../../lib/description-links';

import {
  managerChipKind,
  originalQuestionOf,
  type ManagerQuestionState,
} from '../../viewmodel/reframed-question-vm';
import { FeedbackResponse } from './FeedbackResponse';
import { ManagerComposing, ManagerDispositionChip, ManagerNote } from './ManagerDisposition';
import { QuestionStrip } from './QuestionStrip';
import { ReframedOriginal } from './ReframedOriginal';

export interface OpenQuestionsProps {
  questions: readonly FeedbackResponseItem[];
  openId: string | null;
  /** The element the open form stops above (QuestionStrip `bottomEdge`). */
  bottomEdge?: () => Element | undefined;
  onOpen: (id: string | null) => void;
  asker: (item: FeedbackResponseItem) => string;
  /** An answer the server did not record: the question and why (FB-6). */
  error: { id: string; message: string } | null;
  retrying: string | null;
  /** Sends the answer again; true once recorded. */
  onRetry: (id: string) => Promise<boolean>;
  /** Sends an answer; true once the server recorded it. */
  onRespond: (id: string, response: unknown) => Promise<boolean>;
  /** The question whose form takes the focus when it opens (the inbox's Next). */
  focusFormOf?: string | null;
  onFormFocused?: () => void;
  /** The Manager's state on a question (TDP-AREQ26); none: no Manager drawn. */
  manager?: (item: FeedbackResponseItem) => ManagerQuestionState | undefined;
  /** Stops the Manager composing a reframed question for `item`. */
  onStopComposing?: (item: FeedbackResponseItem) => void;
  /**
   * The original question's text when it is no open request here (a blocked
   * question the inbox names), for a reframed question's header.
   */
  originalText?: (reframed: FeedbackResponseItem) => string | undefined;
  /**
   * The asking session's view inside a reframed question's form, built once
   * per open form (untracked: it follows the question through `reframed`).
   */
  sessionView?: (reframed: () => FeedbackResponseItem) => JSX.Element;
  /**
   * Resolves the paths and URLs in an option's description (the terminal's
   * resolver, TLINK-AREQ2), against the asking session's workspace.
   */
  linkResolver?: DescriptionLinkResolver;
  /** Opens a linked file in the files sidebar (TLINK-AREQ3). */
  onOpenFileLink?: (target: LinkTarget) => void;
}

export function OpenQuestions(props: OpenQuestionsProps): JSX.Element {
  const rowExtras = (item: FeedbackResponseItem): JSX.Element => {
    const state = props.manager?.(item);
    if (state?.composing)
      return (
        <ManagerComposing
          {...(props.onStopComposing ? { onStop: () => props.onStopComposing!(item) } : {})}
        />
      );
    const chip = managerChipKind(state);
    return chip ? (
      <span class="flex h-7 flex-none items-center">
        <ManagerDispositionChip kind={chip} />
      </span>
    ) : undefined;
  };
  return (
    <Show when={props.questions.length > 0}>
      <QuestionStrip
        questions={props.questions}
        openId={props.openId}
        {...(props.bottomEdge ? { bottomEdge: props.bottomEdge } : {})}
        onOpen={props.onOpen}
        asker={props.asker}
        error={props.error}
        retrying={props.retrying}
        onRetry={async id => {
          if (await props.onRetry(id)) props.onOpen(null);
        }}
        {...(props.manager ? { rowExtras } : {})}
        focusFormOf={props.focusFormOf ?? null}
        {...(props.onFormFocused ? { onFormFocused: props.onFormFocused } : {})}
        form={item => (
          <FeedbackQuestionForm
            item={item}
            questions={props.questions}
            asker={props.asker}
            error={props.error}
            respond={async (feedbackId, response) => {
              if (await props.onRespond(feedbackId, response)) props.onOpen(null);
            }}
            onCancel={() => props.onOpen(null)}
            {...(props.manager ? { manager: props.manager } : {})}
            {...(props.originalText ? { originalText: props.originalText } : {})}
            {...(props.sessionView ? { sessionView: props.sessionView } : {})}
            {...(props.linkResolver ? { linkResolver: props.linkResolver } : {})}
            {...(props.onOpenFileLink ? { onOpenFileLink: props.onOpenFileLink } : {})}
          />
        )}
      />
    </Show>
  );
}

export interface FeedbackQuestionFormProps {
  /** The question (a feedback request) the form answers. */
  item: () => FeedbackResponseItem;
  /** The open questions beside it (a reframed question's original is among them). */
  questions: readonly FeedbackResponseItem[];
  asker: (item: FeedbackResponseItem) => string;
  /** An answer the server did not record: the question and why (FB-6). */
  error: { id: string; message: string } | null;
  /** Sends the answer. */
  respond: (feedbackId: string, response: unknown) => Promise<void>;
  onCancel?: () => void;
  manager?: (item: FeedbackResponseItem) => ManagerQuestionState | undefined;
  originalText?: (reframed: FeedbackResponseItem) => string | undefined;
  sessionView?: (reframed: () => FeedbackResponseItem) => JSX.Element;
  linkResolver?: DescriptionLinkResolver;
  onOpenFileLink?: (target: LinkTarget) => void;
}

/**
 * One question's form: the Manager's note on a passed-on question, a
 * reframed question's original and asking session (TDP-AREQ26), the feedback
 * form itself (`FeedbackResponse`, with the related-options matrix), and
 * **Send draft** for a Manager's proposal. The open-questions strip opens it
 * in place; the inbox page's cards mount it as the card's body
 * (WINBOX-AREQ2), so the two are one form.
 */
export function FeedbackQuestionForm(props: FeedbackQuestionFormProps): JSX.Element {
  const item = props.item;
  const respond = props.respond;
  const state = () => props.manager?.(item());
  const original = () =>
    item().reframes ? originalQuestionOf(item(), props.questions) : undefined;
  const note = () => {
    const disposition = state()?.disposition;
    return disposition?.kind === 'passed_on' || disposition?.kind === 'proposed'
      ? disposition.reason
      : undefined;
  };
  const sendError = () => {
    const message = props.error?.message ?? '';
    return format(
      t({
        comment: "An answer the server did not record; message is the server's reason",
      })`The answer was not sent: ${message}`,
    );
  };
  return (
    <>
      <Show when={props.error?.id === item().id}>
        <p
          class="m-0 border-b border-b-bdr-subtle bg-status-error-bg px-2 py-2 text-xs text-status-error-text"
          role="alert"
          data-testid="feedback-request-error"
        >
          {sendError()}
        </p>
      </Show>
      {/* A passed-on item: the Manager's note, one plain line above the
                  agent's question. */}
      <Show when={note()}>{text => <ManagerNote note={text()} />}</Show>
      {/* A reframed question: the original, collapsed, and the asking
                  session (TDP-AREQ26). */}
      <Show when={item().reframes}>
        <ReframedOriginal
          asker={original() ? props.asker(original()!) : format(t`The agent`)}
          question={original()?.question ?? props.originalText?.(item()) ?? ''}
          options={original()?.options}
        />
        {untrack(() => props.sessionView?.(item))}
      </Show>
      <div class="contents" data-question-controls="">
        <Show when={item().id} keyed>
          <FeedbackResponse
            feedbackId={item().id}
            taskId={item().taskId}
            feedbackType={item().type}
            question={item().question}
            {...(item().options != null ? { options: item().options! } : {})}
            {...(item().questions != null ? { questions: item().questions! } : {})}
            {...(item().attachments != null ? { attachments: item().attachments! } : {})}
            {...(item().context != null ? { context: item().context } : {})}
            {...(item().expiresAt != null ? { expiresAt: item().expiresAt! } : {})}
            {...(item().links?.content != null ? { contentUrl: item().links!.content! } : {})}
            onRespond={respond}
            {...(props.onCancel ? { onCancel: props.onCancel } : {})}
            {...(props.linkResolver
              ? {
                  linkify: (text: string) =>
                    linkDescription(props.linkResolver, item().sessionId, text),
                }
              : {})}
            {...(props.onOpenFileLink ? { onOpenFileLink: props.onOpenFileLink } : {})}
          />
        </Show>
      </div>
      <Show when={state()?.proposal !== undefined}>
        <div class="flex justify-end px-2 pb-2">
          <button
            type="button"
            class="btn btn-secondary btn-sm"
            data-testid="manager-send-draft"
            title={format(t`Send the Manager's proposed answer`)}
            onClick={() => void respond(item().id, state()!.proposal)}
          >
            {format(t`Send draft`)}
          </button>
        </div>
      </Show>
    </>
  );
}
