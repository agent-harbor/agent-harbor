// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { Present } from '@agent-harbor/webui-shared/components/common/Present';
import { Component, Index, Show, For, createMemo, createSignal } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import {
  FeedbackAnnotationVM,
  appendAnnotationsToResponse,
  attachmentAnnotationKey,
  isAnnotatableAttachment,
} from '@agent-harbor/webui-shared/viewmodel/feedback-annotation-vm';
import {
  presentFeedbackAttachment,
  requestMockupDisclaimer,
  type MockupDisclaimer,
} from '@agent-harbor/webui-shared/viewmodel/mockup-disclaimer-vm';
import {
  feedbackPresentedItems,
  resolveFeedbackContentSrc,
  variantCandidates,
} from '@agent-harbor/webui-shared/viewmodel/feedback-presentation-vm';
import {
  AnnotatableAttachment,
  AnnotationTools,
  MARK_LABELS,
  type AnnotationContext,
  type FeedbackAttachment,
  type FeedbackOption,
} from './feedback-attachments';
import type { FeedbackQuestion } from '@agent-harbor/rest-client';
import {
  EMPTY_SELECTION,
  answersOf,
  resolveRelatedOptions,
  type RelatedSelection,
} from '@agent-harbor/webui-shared/viewmodel/related-options';
import { FeedbackFormFrame } from './FeedbackFormFrame';
import { FeedbackFullScreen } from './FeedbackFullScreen';
import { Description, RelatedOptionsForm } from './RelatedOptionsForm';
import type { DescriptionLinker } from '../../lib/description-links';
import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';
import { ComposerTextarea } from '@agent-harbor/webui-shared/components/common/ComposerTextarea';

interface FeedbackResponseProps {
  feedbackId: string;
  taskId?: string;
  feedbackType: 'confirmation' | 'options' | 'question' | 'information' | 'custom_form';
  /** The question: the full-screen viewer's title (the open row shows it). */
  question: string;
  options?: FeedbackOption[];
  /** A related-options request's questions (specs/Agent-Feedback.md § "Related options"). */
  questions?: FeedbackQuestion[];
  attachments?: FeedbackAttachment[];
  context?: unknown;
  contentUrl?: string;
  expiresAt?: string;
  onRespond: (feedbackId: string, response: unknown) => void;
  /** The agent's page cancelled (`ah.feedback.cancel`): close the form, the request stays open. */
  onCancel?: () => void;
  /**
   * Finds the links in an option's description, its paths resolved in the
   * asking session's workspace (`lib/description-links`); absent: plain.
   */
  linkify?: DescriptionLinker | undefined;
  /** Opens a linked file in the files sidebar (TLINK-AREQ3). */
  onOpenFileLink?: ((target: LinkTarget) => void) | undefined;
}

/** Tool picker plus the list of marks with their anchored comments. */
const AnnotationPanel: Component<{ annotation: AnnotationContext }> = props => {
  const items = createMemo(() => {
    props.annotation.version();
    return [...props.annotation.vm.all];
  });
  return (
    <div class="mt-3 rounded-md border border-bdr p-2" data-testid="feedback-annotation-panel">
      <AnnotationTools annotation={props.annotation} />
      <Show when={items().length > 0}>
        <ol class="mt-2 space-y-1 ps-0" data-testid="feedback-annotation-list">
          <Index each={items()}>
            {(item, index) => {
              const number = index + 1;
              const markLine = () => {
                const mark = format(MARK_LABELS[item().mark.kind]);
                const attachment = item().attachmentId;
                return format(
                  t({
                    comment:
                      'One annotation in the marks list; number is its position, mark its kind (e.g. Box), attachment the attachment id',
                  })`${number}. ${mark} on ${attachment}`,
                );
              };
              return (
                <li
                  class="flex list-none items-center gap-2 text-xs text-secondary"
                  data-testid="feedback-annotation-item"
                  data-kind={item().mark.kind}
                >
                  <span class="shrink-0">{markLine()}</span>
                  <input
                    type="text"
                    value={item().comment ?? ''}
                    onInput={event =>
                      props.annotation.vm.setComment(index, event.currentTarget.value)
                    }
                    placeholder={format(t`Comment on this mark`)}
                    aria-label={format(
                      t({
                        comment: "number is the mark's position in the list",
                      })`Comment on mark ${number}`,
                    )}
                    dir="auto"
                    data-testid="feedback-annotation-comment"
                    class="h-7 min-w-0 flex-1 rounded border border-bdr-interactive bg-surface-input px-2 text-primary focus-ring"
                  />
                  <button
                    type="button"
                    onClick={() => props.annotation.vm.remove(index)}
                    aria-label={format(
                      t({
                        comment: "number is the mark's position in the list",
                      })`Remove mark ${number}`,
                    )}
                    data-testid="feedback-annotation-remove"
                    class="btn btn-ghost btn-sm"
                  >
                    {format(t`Remove`)}
                  </button>
                </li>
              );
            }}
          </Index>
        </ol>
      </Show>
    </div>
  );
};

/**
 * The disclaimer of a mockup derived from the user's own product, shown on
 * the mockup itself, above it and inside the same figure, so it cannot be
 * looked at without being read (specs/Agent-Feedback.md § "Derived
 * mockups"). The text comes from the shared viewmodel and states both
 * halves: a mockup, not the product; differences are mockup artifacts, not
 * proposed changes.
 */
const MockupDisclaimerBanner: Component<{
  disclaimer: MockupDisclaimer;
  attachmentId: string;
}> = props => (
  <div
    role="note"
    aria-label={format(t`Mockup disclaimer`)}
    data-testid="mockup-disclaimer"
    data-attachment-id={props.attachmentId}
    class="mb-2 max-w-[72ch] rounded-md border-2 border-status-warning bg-status-warning/10 px-3 py-2 text-sm text-primary"
  >
    <p class="m-0 font-semibold">{props.disclaimer.mockup}</p>
    <p class="m-0 mt-0.5">{props.disclaimer.differences}</p>
  </div>
);

/**
 * The full-screen button under every presented item: images, videos, rendered
 * pages and the agent's form (Agent-Feedback.md § WebUI presentation).
 */
const FullScreenButton: Component<{
  /** The button's accessible name, a whole phrase ("View the image full screen"). */
  label: string;
  onClick: () => void;
  testId?: string;
  text?: string;
}> = props => (
  <button
    type="button"
    class="mt-1 inline-flex min-h-6 cursor-pointer items-center gap-1 rounded px-1.5 text-xs text-brand hover:bg-surface-hover focus-ring"
    aria-label={props.label}
    data-testid={props.testId ?? 'feedback-attachment-fullscreen'}
    onClick={() => props.onClick()}
  >
    <span aria-hidden="true">⤢</span> {props.text ?? format(t`Full screen`)}
  </button>
);

/** The full-screen button's accessible name for an attachment. */
const fullScreenLabel = (attachment: FeedbackAttachment): string => {
  const caption = attachment.caption;
  if (caption !== undefined)
    return format(
      t({
        comment: "caption is the attachment's caption, written by the agent",
      })`View ${caption} full screen`,
    );
  switch (attachment.type) {
    case 'image':
      return format(t`View the image full screen`);
    case 'video':
      return format(t`View the video full screen`);
    case 'url':
      return format(t`View the page full screen`);
  }
};

const AttachmentList: Component<{
  attachments?: FeedbackAttachment[] | undefined;
  contentUrl?: string | undefined;
  annotation?: AnnotationContext | undefined;
  /** Opens an attachment in the full-screen viewer. */
  onFullScreen?: ((attachment: FeedbackAttachment) => void) | undefined;
}> = props => (
  <Show when={props.attachments?.length}>
    <div class="mt-3 grid gap-3">
      <For each={props.attachments}>
        {attachment => (
          <figure class="m-0">
            {/* Presented through the shared viewmodel, which pairs a derived
                mockup with its disclaimer (the request was checked as a whole
                before any attachment is rendered). */}
            <Present when={presentFeedbackAttachment(attachment).disclaimer}>
              {disclaimer => (
                <MockupDisclaimerBanner
                  disclaimer={disclaimer()}
                  attachmentId={attachmentAnnotationKey(attachment)}
                />
              )}
            </Present>
            <Show when={attachment.type === 'image' && !props.annotation}>
              <img
                src={resolveFeedbackContentSrc(props.contentUrl, attachment.src)}
                alt={attachment.caption ?? ''}
                width={attachment.width}
                height={attachment.height}
                class="max-w-full rounded border border-bdr bg-surface-inset"
              />
            </Show>
            <Present when={isAnnotatableAttachment(attachment) && props.annotation}>
              {annotation => (
                <AnnotatableAttachment
                  attachment={attachment}
                  src={resolveFeedbackContentSrc(props.contentUrl, attachment.src)}
                  annotation={annotation()}
                />
              )}
            </Present>
            <Show when={attachment.type === 'video'}>
              <video
                controls
                src={resolveFeedbackContentSrc(props.contentUrl, attachment.src)}
                width={attachment.width}
                height={attachment.height}
                class="max-w-full rounded border border-bdr bg-surface-inset"
              />
            </Show>
            <Show when={attachment.type === 'url'}>
              <a
                href={resolveFeedbackContentSrc(props.contentUrl, attachment.src)}
                target="_blank"
                rel="noopener noreferrer"
                class="break-all text-sm text-brand hover:underline"
                dir="auto"
              >
                {attachment.caption ?? attachment.src}
              </a>
            </Show>
            <Show when={props.onFullScreen}>
              {open => (
                <div>
                  <FullScreenButton
                    label={fullScreenLabel(attachment)}
                    onClick={() => open()(attachment)}
                  />
                </div>
              )}
            </Show>
            <Show when={attachment.caption && attachment.type !== 'url'}>
              <figcaption class="mt-1 text-xs text-secondary" dir="auto">
                {attachment.caption}
              </figcaption>
            </Show>
          </figure>
        )}
      </For>
    </div>
  </Show>
);

/** Inline feedback response form */
export const FeedbackResponse: Component<FeedbackResponseProps> = props => {
  const [textResponse, setTextResponse] = createSignal('');
  const [selectedOption, setSelectedOption] = createSignal<string | null>(null);
  const [annotationError, setAnnotationError] = createSignal<string | null>(null);
  const [annotationVersion, setAnnotationVersion] = createSignal(0);
  const feedbackType = () => props.feedbackType.toLowerCase().replace('customform', 'custom_form');

  // Everything the request presents (the form, its attachments, then each
  // option's), in the order full screen walks it.
  const presented = createMemo(() =>
    feedbackPresentedItems({
      type: feedbackType(),
      contentUrl: props.contentUrl,
      attachments: props.attachments,
      options: props.options,
    }),
  );
  const candidates = createMemo(() =>
    variantCandidates({
      type: feedbackType(),
      contentUrl: props.contentUrl,
      attachments: props.attachments,
      options: props.options,
    }),
  );
  const [fullScreen, setFullScreen] = createSignal<{ index: number; sideBySide: boolean } | null>(
    null,
  );
  const openFullScreen = (attachment: FeedbackAttachment) => {
    const index = presented().findIndex(item => item.attachment === attachment);
    setFullScreen({ index: index < 0 ? 0 : index, sideBySide: false });
  };
  const openFormFullScreen = () => {
    const index = presented().findIndex(item => item.kind === 'form');
    setFullScreen({ index: index < 0 ? 0 : index, sideBySide: false });
  };

  // A request whose mockup is marked derived without its disclaimer is not
  // presented at all: neither the mockup nor the means to answer about it
  // (specs/Agent-Feedback.md § "Derived mockups").
  const disclaimerRefusal = createMemo(() => {
    try {
      requestMockupDisclaimer({
        attachments: props.attachments,
        options: props.options,
      });
      return null;
    } catch (error) {
      return error instanceof Error ? error.message : String(error);
    }
  });

  // One VM per request: marks on every attachment (the request's own and each
  // option's) are collected together and submitted with the response.
  const annotationVm = new FeedbackAnnotationVM(() => setAnnotationVersion(v => v + 1));
  const annotation: AnnotationContext = { vm: annotationVm, version: annotationVersion };
  const annotatable = createMemo(() =>
    [...(props.attachments ?? []), ...(props.options ?? []).flatMap(o => o.attachments ?? [])].some(
      isAnnotatableAttachment,
    ),
  );

  /**
   * Submit `response` with the user's marks merged into
   * `response.annotations` (specs/Agent-Feedback.md § "Annotations"). The
   * merge is shared with every other renderer through webui-shared.
   */
  const respond = (response: unknown) => {
    const merged = appendAnnotationsToResponse(response, annotationVm.toWire());
    if (!merged.ok) {
      setAnnotationError(merged.error);
      return;
    }
    setAnnotationError(null);
    props.onRespond(props.feedbackId, merged.response);
  };

  const handleConfirm = (confirmed: boolean) => {
    respond({ confirmed });
  };

  const handleOptionSelect = () => {
    const selected = selectedOption();
    if (selected) {
      respond({ selectedOptions: [selected] });
    }
  };

  // A related-options request: its questions drawn as one decision, answered
  // with the chosen labels per header. The server refused a request whose
  // questions do not resolve, so a failure here is shown, never guessed past.
  const related = createMemo(() =>
    props.questions?.length ? resolveRelatedOptions(props.questions) : undefined,
  );
  const [relatedSelection, setRelatedSelection] = createSignal<RelatedSelection>(EMPTY_SELECTION);
  const relatedReady = () => {
    const result = related();
    return result?.ok ? result.related : undefined;
  };
  const handleRelatedSubmit = () => {
    const resolved = relatedReady();
    if (resolved && relatedSelection().chosen.length > 0)
      respond(answersOf(resolved, relatedSelection()));
  };

  // The form's own buttons, in the sticky action row: every type but the
  // agent's form (which has its own) and a request that cannot be shown.
  const hostActions = () =>
    !disclaimerRefusal() &&
    ['confirmation', 'options', 'question', 'information'].includes(feedbackType());

  const handleTextSubmit = () => {
    respond({ text: textResponse() });
  };

  return (
    <div
      class="px-2"
      classList={{
        'pb-3': !hostActions(),
        // The agent's form shrinks to the room the open form has, so its own
        // submit row stays in view (FeedbackFormFrame, FB-28).
        'flex min-h-0 flex-col items-start': feedbackType() === 'custom_form',
      }}
    >
      {/* No header of its own: the form opens inside its question's row,
          and the row (the kind chip, who asks, the question) is its header
          (FB-26). */}
      <Show
        when={!disclaimerRefusal()}
        fallback={
          <p
            class="mt-2 text-sm text-status-error"
            role="alert"
            data-testid="mockup-disclaimer-refusal"
          >
            {(() => {
              const reason = disclaimerRefusal() ?? '';
              return format(
                t({
                  comment: 'A feedback request refused before it is shown; reason says why',
                })`This request cannot be shown: ${reason}`,
              );
            })()}
          </p>
        }
      >
        <AttachmentList
          attachments={props.attachments}
          contentUrl={props.contentUrl}
          annotation={annotatable() ? annotation : undefined}
          onFullScreen={openFullScreen}
        />
        <Show when={fullScreen()}>
          {view => (
            <FeedbackFullScreen
              title={props.question}
              items={presented()}
              index={Math.min(view().index, presented().length - 1)}
              onIndex={index => setFullScreen({ ...view(), index })}
              onClose={() => setFullScreen(null)}
              annotation={annotatable() ? annotation : undefined}
              candidates={candidates()}
              sideBySide={view().sideBySide}
              selectedOption={selectedOption()}
              onChoose={setSelectedOption}
              {...(feedbackType() === 'options' ? { onSendChoice: handleOptionSelect } : {})}
              form={fit => (
                <FeedbackFormFrame
                  src={props.contentUrl!}
                  feedbackId={props.feedbackId}
                  taskId={props.taskId}
                  context={props.context}
                  title={(() => {
                    const id = props.feedbackId;
                    return format(
                      t({
                        comment: "Title of the agent's form frame; id is the feedback request id",
                      })`Feedback form ${id}, full screen`,
                    );
                  })()}
                  onSubmit={respond}
                  onCancel={() => {
                    setFullScreen(null);
                    props.onCancel?.();
                  }}
                  fit={fit}
                  testId="feedback-fullscreen-form"
                />
              )}
            />
          )}
        </Show>

        <Show when={annotatable()}>
          <AnnotationPanel annotation={annotation} />
        </Show>
        <Show when={annotationError()}>
          <p
            class="mt-2 text-xs text-status-error"
            role="alert"
            data-testid="feedback-annotation-error"
          >
            {annotationError()}
          </p>
        </Show>

        <Show when={feedbackType() === 'custom_form' && props.contentUrl}>
          {src => (
            <>
              <FeedbackFormFrame
                src={src()}
                feedbackId={props.feedbackId}
                taskId={props.taskId}
                context={props.context}
                title={(() => {
                  const id = props.feedbackId;
                  return format(
                    t({
                      comment: "Title of the agent's form frame; id is the feedback request id",
                    })`Feedback form ${id}`,
                  );
                })()}
                onSubmit={respond}
                onCancel={() => props.onCancel?.()}
                testId="feedback-form-frame"
              />
              <FullScreenButton
                label={format(t`View the agent's form full screen`)}
                onClick={openFormFullScreen}
                testId="feedback-form-fullscreen"
              />
            </>
          )}
        </Show>

        {/* Related options: up to four questions drawn as one decision. */}
        <Show when={feedbackType() === 'options' && related()}>
          {result => (
            <Show
              when={result().ok && relatedReady()}
              fallback={
                <p class="mt-2 text-sm text-status-error" role="alert">
                  {(() => {
                    const reason = (result() as { ok: false; error: string }).error;
                    return format(
                      t({
                        comment: 'A related-options request that does not resolve; reason says why',
                      })`These questions cannot be shown: ${reason}`,
                    );
                  })()}
                </p>
              }
            >
              {resolved => (
                <RelatedOptionsForm
                  feedbackId={props.feedbackId}
                  related={resolved()}
                  selection={relatedSelection()}
                  onChange={setRelatedSelection}
                  linkify={props.linkify}
                  onOpenFile={props.onOpenFileLink}
                />
              )}
            </Show>
          )}
        </Show>

        {/* Options: Radio buttons */}
        <Show when={feedbackType() === 'options' && !related() && props.options}>
          <div class="mt-2">
            {/* A variant comparison: the candidates side by side, full screen. */}
            <Show when={candidates().length >= 2}>
              <FullScreenButton
                label={format(t`View the candidates side by side full screen`)}
                onClick={() => setFullScreen({ index: 0, sideBySide: true })}
                testId="feedback-compare-side-by-side"
                text={format(t`Compare side by side`)}
              />
            </Show>
            <For each={props.options}>
              {opt => (
                <div class="py-1">
                  <label class="flex cursor-pointer items-center gap-2 text-sm text-primary">
                    <input
                      type="radio"
                      name={`feedback-${props.feedbackId}`}
                      value={opt.id}
                      checked={selectedOption() === opt.id}
                      onChange={() => setSelectedOption(opt.id)}
                    />
                    <span dir="auto">{opt.label}</span>
                  </label>
                  <Show when={opt.description}>
                    {description => (
                      <p
                        class="mb-0 ms-6 mt-0.5 max-w-[72ch] text-[13px] text-secondary"
                        dir="auto"
                      >
                        <Description
                          text={description()}
                          linkify={props.linkify}
                          onOpenFile={props.onOpenFileLink}
                        />
                      </p>
                    )}
                  </Show>
                  <div class="ms-6">
                    <AttachmentList
                      attachments={opt.attachments}
                      contentUrl={props.contentUrl}
                      annotation={annotatable() ? annotation : undefined}
                      onFullScreen={openFullScreen}
                    />
                  </div>
                </div>
              )}
            </For>
          </div>
        </Show>

        {/* Question: a labelled multi-line field (FB-10). */}
        <Show when={feedbackType() === 'question'}>
          <div class="mt-3">
            <label
              for={`feedback-answer-${props.feedbackId}`}
              class="mb-1 block text-xs font-medium text-secondary"
            >
              {format(t`Your answer`)}
            </label>
            <ComposerTextarea
              id={`feedback-answer-${props.feedbackId}`}
              value={textResponse()}
              onInput={e => setTextResponse(e.currentTarget.value)}
              placeholder={format(t`Type your answer…`)}
              dir="auto"
              class="block w-full rounded-md border border-bdr-interactive bg-surface-input p-2 font-[inherit] text-sm text-primary placeholder:text-muted focus-ring"
              data-testid="feedback-response-textarea"
            />
          </div>
        </Show>
      </Show>
      {/* The host's actions, in a row that stays at the open row's bottom
          edge while a long form scrolls under it (FB-28): one primary. */}
      <Show when={hostActions()}>
        <div
          class="sticky bottom-0 -mx-2 mt-3 flex items-center justify-end gap-2 border-t border-bdr-subtle bg-surface-popup px-2 py-2"
          data-testid="feedback-response-actions"
        >
          <Show when={feedbackType() === 'confirmation'}>
            <button type="button" class="btn btn-secondary" onClick={() => handleConfirm(false)}>
              {format(t`Reject`)}
            </button>
            <button type="button" class="btn btn-primary" onClick={() => handleConfirm(true)}>
              {format(t`Approve`)}
            </button>
          </Show>
          <Show when={feedbackType() === 'options' && !related()}>
            <button
              type="button"
              class="btn btn-primary"
              onClick={handleOptionSelect}
              disabled={!selectedOption()}
              data-testid="feedback-response-submit"
            >
              {format(t`Submit`)}
            </button>
          </Show>
          {/* Submit stays available while a choice was just cleared: the
              server checks the answer anyway. */}
          <Show when={feedbackType() === 'options' && related()}>
            <button
              type="button"
              class="btn btn-primary"
              onClick={handleRelatedSubmit}
              disabled={!relatedReady() || relatedSelection().chosen.length === 0}
              data-testid="feedback-response-submit"
            >
              {format(t`Submit`)}
            </button>
          </Show>
          <Show when={feedbackType() === 'question'}>
            <button
              type="button"
              class="btn btn-primary"
              onClick={handleTextSubmit}
              disabled={!textResponse()}
              data-testid="feedback-response-submit"
            >
              {format(t`Submit`)}
            </button>
          </Show>
          <Show when={feedbackType() === 'information'}>
            <button
              type="button"
              class="btn btn-primary"
              onClick={() => respond({ acknowledged: true })}
            >
              {format(t`Acknowledge`)}
            </button>
          </Show>
        </div>
      </Show>
    </div>
  );
};

export default FeedbackResponse;
