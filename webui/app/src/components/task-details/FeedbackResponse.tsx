// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { Present } from '../../lib/Present';
import { Component, Index, Show, For, createMemo, createSignal } from 'solid-js';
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
import { feedbackRequestKindLabel } from '@agent-harbor/webui-shared/viewmodel/feedback-question-vm';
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
import { FeedbackFormFrame } from './FeedbackFormFrame';
import { FeedbackFullScreen } from './FeedbackFullScreen';

interface FeedbackResponseProps {
  feedbackId: string;
  taskId?: string;
  feedbackType: 'confirmation' | 'options' | 'question' | 'information' | 'custom_form';
  question: string;
  /** Who asks (the session or agent name), shown after the kind in the form's header. */
  asker?: string;
  options?: FeedbackOption[];
  attachments?: FeedbackAttachment[];
  context?: unknown;
  contentUrl?: string;
  expiresAt?: string;
  onRespond: (feedbackId: string, response: unknown) => void;
  /** The agent's page cancelled (`ah.feedback.cancel`): close the form, the request stays open. */
  onCancel?: () => void;
}

/** Tool picker plus the list of marks with their anchored comments. */
const AnnotationPanel: Component<{ annotation: AnnotationContext }> = props => {
  const items = createMemo(() => {
    props.annotation.version();
    return [...props.annotation.vm.all];
  });
  return (
    <div class="mt-3 rounded border border-gray-700 p-2" data-testid="feedback-annotation-panel">
      <AnnotationTools annotation={props.annotation} />
      <Show when={items().length > 0}>
        <ol class="mt-2 space-y-1 pl-0" data-testid="feedback-annotation-list">
          <Index each={items()}>
            {(item, index) => (
              <li
                class="flex list-none items-center gap-2 text-xs text-gray-300"
                data-testid="feedback-annotation-item"
                data-kind={item().mark.kind}
              >
                <span class="shrink-0">
                  {index + 1}. {MARK_LABELS[item().mark.kind]} on {item().attachmentId}
                </span>
                <input
                  type="text"
                  value={item().comment ?? ''}
                  onInput={event =>
                    props.annotation.vm.setComment(index, event.currentTarget.value)
                  }
                  placeholder="Comment on this mark"
                  aria-label={`Comment on mark ${index + 1}`}
                  data-testid="feedback-annotation-comment"
                  class="min-w-0 flex-1 rounded border border-gray-700 bg-gray-800 px-1.5 py-0.5 text-gray-200 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
                />
                <button
                  type="button"
                  onClick={() => props.annotation.vm.remove(index)}
                  aria-label={`Remove mark ${index + 1}`}
                  data-testid="feedback-annotation-remove"
                  class="cursor-pointer text-gray-400 hover:text-red-400 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
                >
                  Remove
                </button>
              </li>
            )}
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
    aria-label="Mockup disclaimer"
    data-testid="mockup-disclaimer"
    data-attachment-id={props.attachmentId}
    class="mb-2 rounded border-2 border-amber-400 bg-amber-950 px-3 py-2 text-sm text-amber-100"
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
  label: string;
  onClick: () => void;
  testId?: string;
  text?: string;
}> = props => (
  <button
    type="button"
    class="mt-1 inline-flex cursor-pointer items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-cyan-400 hover:bg-cyan-500/10 hover:text-cyan-300 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
    aria-label={`View ${props.label} full screen`}
    data-testid={props.testId ?? 'feedback-attachment-fullscreen'}
    onClick={() => props.onClick()}
  >
    <span aria-hidden="true">⤢</span> {props.text ?? 'Full screen'}
  </button>
);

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
                class="max-w-full rounded border border-gray-700 bg-gray-950"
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
                class="max-w-full rounded border border-gray-700 bg-gray-950"
              />
            </Show>
            <Show when={attachment.type === 'url'}>
              <a
                href={resolveFeedbackContentSrc(props.contentUrl, attachment.src)}
                target="_blank"
                rel="noopener noreferrer"
                class="text-cyan-400 text-sm hover:text-cyan-300 break-all"
              >
                {attachment.caption ?? attachment.src}
              </a>
            </Show>
            <Show when={props.onFullScreen}>
              {open => (
                <div>
                  <FullScreenButton
                    label={
                      attachment.caption ??
                      `the ${attachment.type === 'url' ? 'page' : attachment.type}`
                    }
                    onClick={() => open()(attachment)}
                  />
                </div>
              )}
            </Show>
            <Show when={attachment.caption && attachment.type !== 'url'}>
              <figcaption class="text-xs text-gray-400 mt-1">{attachment.caption}</figcaption>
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

  const handleTextSubmit = () => {
    respond({ text: textResponse() });
  };

  return (
    <div class="bg-gray-900 border border-amber-500/30 rounded-lg p-4">
      {/* "Question" ("Notice"), who asks, then the title (TDP-AREQ22, amended
          2026-11-19, later): the user's side of a feedback request. */}
      <p class="m-0 text-xs text-gray-400" data-testid="feedback-response-kind">
        <span class="font-semibold text-amber-300">
          {feedbackRequestKindLabel(props.feedbackType)}
        </span>
        <Show when={props.asker}>{asker => <span> · {asker()}</span>}</Show>
      </p>
      <p class="text-gray-200 font-semibold mt-1">{props.question}</p>
      <Show
        when={!disclaimerRefusal()}
        fallback={
          <p class="mt-2 text-sm text-red-400" role="alert" data-testid="mockup-disclaimer-refusal">
            This request cannot be shown: {disclaimerRefusal()}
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
                  title={`Feedback form ${props.feedbackId}, full screen`}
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
          <p class="mt-2 text-xs text-red-400" role="alert" data-testid="feedback-annotation-error">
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
                title={`Feedback form ${props.feedbackId}`}
                onSubmit={respond}
                onCancel={() => props.onCancel?.()}
                testId="feedback-form-frame"
              />
              <FullScreenButton
                label="the agent's form"
                onClick={openFormFullScreen}
                testId="feedback-form-fullscreen"
              />
            </>
          )}
        </Show>

        {/* Confirmation: Approve / Reject */}
        <Show when={feedbackType() === 'confirmation'}>
          <div class="flex gap-2 mt-2">
            <button
              onClick={() => handleConfirm(true)}
              class="bg-green-600 hover:bg-green-500 text-white rounded px-4 py-1.5 text-sm cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
            >
              Approve
            </button>
            <button
              onClick={() => handleConfirm(false)}
              class="bg-red-600 hover:bg-red-500 text-white rounded px-4 py-1.5 text-sm cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
            >
              Reject
            </button>
          </div>
        </Show>

        {/* Options: Radio buttons */}
        <Show when={feedbackType() === 'options' && props.options}>
          <div class="mt-2">
            {/* A variant comparison: the candidates side by side, full screen. */}
            <Show when={candidates().length >= 2}>
              <FullScreenButton
                label="the candidates side by side"
                onClick={() => setFullScreen({ index: 0, sideBySide: true })}
                testId="feedback-compare-side-by-side"
                text="Compare side by side"
              />
            </Show>
            <For each={props.options}>
              {opt => (
                <div class="py-1">
                  <label class="block text-gray-300 text-sm cursor-pointer">
                    <input
                      type="radio"
                      name={`feedback-${props.feedbackId}`}
                      value={opt.id}
                      checked={selectedOption() === opt.id}
                      onChange={() => setSelectedOption(opt.id)}
                      class="mr-1"
                    />{' '}
                    {opt.label}
                  </label>
                  <Show when={opt.description}>
                    <p class="ml-5 mt-0.5 mb-0 text-xs text-gray-400">{opt.description}</p>
                  </Show>
                  <div class="ml-5">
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
            <button
              onClick={handleOptionSelect}
              disabled={!selectedOption()}
              class="mt-2 bg-cyan-500 hover:bg-cyan-400 text-gray-950 rounded px-4 py-1.5 text-sm cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
            >
              Submit
            </button>
          </div>
        </Show>

        {/* Question: Text area */}
        <Show when={feedbackType() === 'question'}>
          <div class="mt-2">
            <textarea
              value={textResponse()}
              onInput={e => setTextResponse(e.currentTarget.value)}
              placeholder="Type your response..."
              class="bg-gray-800 border border-gray-700 text-gray-200 rounded p-2 text-sm w-full min-h-[80px] font-[inherit] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
              data-testid="feedback-response-textarea"
            />
            <button
              onClick={handleTextSubmit}
              disabled={!textResponse()}
              class="mt-1 bg-cyan-500 hover:bg-cyan-400 text-gray-950 rounded px-4 py-1.5 text-sm cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
              data-testid="feedback-response-submit"
            >
              Submit
            </button>
          </div>
        </Show>

        {/* Information: Acknowledge */}
        <Show when={feedbackType() === 'information'}>
          <button
            onClick={() => respond({ acknowledged: true })}
            class="mt-2 bg-gray-700 hover:bg-gray-600 text-gray-300 rounded px-4 py-1.5 text-sm cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
          >
            Acknowledged
          </button>
        </Show>
      </Show>
    </div>
  );
};

export default FeedbackResponse;
