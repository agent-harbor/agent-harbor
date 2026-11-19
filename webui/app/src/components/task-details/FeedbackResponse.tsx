// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { Present } from '../../lib/Present';
import {
  Accessor,
  Component,
  Index,
  Show,
  For,
  createMemo,
  createSignal,
  onCleanup,
  onMount,
} from 'solid-js';
import type { AnnotationMark } from '@agent-harbor/rest-client';
import {
  ANNOTATION_TOOLS,
  FeedbackAnnotationVM,
  appendAnnotationsToResponse,
  annotationReferenceSize,
  attachmentAnnotationKey,
  isAnnotatableAttachment,
  markPoints,
  type PixelBox,
  type PixelPoint,
} from '@agent-harbor/webui-shared/viewmodel/feedback-annotation-vm';
import {
  presentFeedbackAttachment,
  requestMockupDisclaimer,
  type MockupDisclaimer,
} from '@agent-harbor/webui-shared/viewmodel/mockup-disclaimer-vm';
import { feedbackRequestKindLabel } from '@agent-harbor/webui-shared/viewmodel/feedback-question-vm';
import {
  ImageLightbox,
  type LightboxImage,
} from '@agent-harbor/webui-shared/components/task-details/ImageLightbox';
import {
  createFeedbackMessageHandler,
  FEEDBACK_PARENT_INIT_TYPE,
  FEEDBACK_PROTOCOL,
} from './feedback-postmessage';

const SANDBOXED_IFRAME_ORIGIN = 'null';

interface FeedbackAttachment {
  /** Stable id annotations use to name this attachment (falls back to src). */
  id?: string;
  type: 'image' | 'video' | 'url';
  src: string;
  width?: number;
  height?: number;
  caption?: string;
  /** The captured screen a derived mockup was built from (implies `derived`). */
  sourceCapture?: { screen: string; src: string };
  /** Marks a mockup derived from the user's own product, with its disclaimer. */
  derived?: { disclaimer: string };
}

interface FeedbackOption {
  id: string;
  label: string;
  description?: string;
  attachments?: FeedbackAttachment[];
}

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
}

function resolveAttachmentSrc(contentUrl: string | undefined, src: string): string {
  if (/^(https?:|data:|blob:)/i.test(src) || !contentUrl) {
    return src;
  }
  const base = contentUrl.endsWith('/') ? contentUrl : `${contentUrl}/`;
  return `${base}${src.replace(/^\/+/, '')}`;
}

/** Shared state an attachment list needs to let the user annotate attachments. */
interface AnnotationContext {
  vm: FeedbackAnnotationVM;
  /** Bumped by the VM on every change; read to subscribe to it. */
  version: Accessor<number>;
}

const MARK_LABELS: Record<AnnotationMark['kind'], string> = {
  pin: 'Comment',
  freehand: 'Drawing',
  rectangle: 'Box',
  ellipse: 'Ellipse',
  arrow: 'Arrow',
  strikethrough: 'Strike-through',
};

/**
 * One mark drawn in the attachment's own coordinate space. The overlay SVG
 * uses `viewBox="0 0 1 1"` with `preserveAspectRatio="none"`, so stored
 * fractions are drawn directly and stay on their spot at any rendered size;
 * `non-scaling-stroke` keeps the line weight constant.
 */
const MarkShape: Component<{ mark: AnnotationMark; draft?: boolean }> = props => {
  const common = () => ({
    fill: 'none',
    stroke: props.mark.kind === 'strikethrough' ? '#f87171' : '#f59e0b',
    'stroke-width': 3,
    'stroke-linecap': 'round' as const,
    'stroke-linejoin': 'round' as const,
    'vector-effect': 'non-scaling-stroke',
    opacity: props.draft ? 0.6 : 1,
    'data-testid': props.draft ? 'feedback-annotation-draft' : 'feedback-annotation-mark',
    'data-kind': props.mark.kind,
  });
  const points = () => markPoints(props.mark);
  const first = () => points()[0] ?? { x: 0, y: 0 };
  const last = () => points()[points().length - 1] ?? first();
  return (
    <>
      <Show when={props.mark.kind === 'freehand'}>
        <polyline
          {...common()}
          points={points()
            .map(p => `${p.x},${p.y}`)
            .join(' ')}
        />
      </Show>
      <Show when={props.mark.kind === 'rectangle'}>
        <rect
          {...common()}
          x={Math.min(first().x, last().x)}
          y={Math.min(first().y, last().y)}
          width={Math.abs(last().x - first().x)}
          height={Math.abs(last().y - first().y)}
        />
      </Show>
      <Show when={props.mark.kind === 'ellipse'}>
        <ellipse
          {...common()}
          cx={(first().x + last().x) / 2}
          cy={(first().y + last().y) / 2}
          rx={Math.abs(last().x - first().x) / 2}
          ry={Math.abs(last().y - first().y) / 2}
        />
      </Show>
      <Show when={props.mark.kind === 'arrow' || props.mark.kind === 'strikethrough'}>
        <line {...common()} x1={first().x} y1={first().y} x2={last().x} y2={last().y} />
      </Show>
    </>
  );
};

/**
 * Rendered HTML laid out at its annotation reference frame and scaled to fit.
 *
 * specs/Agent-Feedback.md § "Coordinate contract" makes a `url` attachment's
 * extent its `width` x `height` reference frame, and requires a renderer that
 * lets the user annotate it to lay the page out at exactly that size. The
 * iframe is therefore always `reference.width` CSS pixels wide (so the page
 * sees the same viewport on a phone, a laptop and an editor panel) and a CSS
 * transform scales it down to the space available. Reflow can never move
 * content under a mark, because the page never reflows.
 *
 * The page is agent-authored and runs sandboxed without same-origin access,
 * exactly like a `custom_form` iframe. It does not receive pointer events: the
 * annotation surface laid over it does, and the link beside it opens the page
 * for interactive use.
 */
const RenderedHtmlFrame: Component<{
  src: string;
  title: string;
  reference: PixelBox;
}> = props => {
  let container: HTMLDivElement | undefined;
  // Scale 1 until the container is first measured on mount (the container
  // clips the overflow meanwhile); the observer keeps it current on resize.
  // Pointer input never depends on it: marks are measured against the
  // overlay, whose box is the container's.
  const [scale, setScale] = createSignal(1);
  onMount(() => {
    const update = () => {
      const width = container?.getBoundingClientRect().width ?? 0;
      if (width > 0) {
        setScale(width / props.reference.width);
      }
    };
    update();
    if (typeof ResizeObserver === 'undefined' || !container) {
      return;
    }
    const observer = new ResizeObserver(update);
    observer.observe(container);
    onCleanup(() => observer.disconnect());
  });
  return (
    <div
      ref={container}
      class="relative overflow-hidden rounded border border-gray-700 bg-white"
      style={{
        width: '100%',
        'max-width': `${props.reference.width}px`,
        'aspect-ratio': `${props.reference.width} / ${props.reference.height}`,
      }}
      data-testid="feedback-rendered-html"
      data-reference-width={props.reference.width}
      data-reference-height={props.reference.height}
    >
      <iframe
        src={props.src}
        title={props.title}
        sandbox="allow-scripts"
        scrolling="no"
        tabIndex={-1}
        class="pointer-events-none absolute left-0 top-0 block border-0"
        style={{
          width: `${props.reference.width}px`,
          height: `${props.reference.height}px`,
          transform: `scale(${scale()})`,
          'transform-origin': '0 0',
        }}
      />
    </div>
  );
};

/**
 * An annotatable attachment — an image, or rendered HTML laid out at its
 * reference frame — with a drawing surface over it. Pointer positions are
 * measured against the box the attachment occupies right now and handed to
 * the shared VM, which stores them in the attachment's coordinate space.
 * Both media kinds share this one surface, so a mark means the same thing on
 * either.
 */
const AnnotatableAttachment: Component<{
  attachment: FeedbackAttachment;
  src: string;
  annotation: AnnotationContext;
}> = props => {
  let surface: SVGSVGElement | undefined;
  const key = () => attachmentAnnotationKey(props.attachment);
  const label = () => props.attachment.caption ?? key();
  const reference = () => annotationReferenceSize(props.attachment);
  const entries = createMemo(() => {
    props.annotation.version();
    return props.annotation.vm.forAttachment(key());
  });
  const draft = createMemo(() => {
    props.annotation.version();
    return props.annotation.vm.draftFor(key());
  });
  const measure = (event: PointerEvent): { point: PixelPoint; box: PixelBox } | null => {
    const rect = surface?.getBoundingClientRect();
    if (!rect || rect.width <= 0 || rect.height <= 0) {
      return null;
    }
    return {
      point: { x: event.clientX - rect.left, y: event.clientY - rect.top },
      box: { width: rect.width, height: rect.height },
    };
  };

  return (
    <div
      class="relative max-w-full align-top"
      classList={{ 'inline-block': !reference(), block: !!reference() }}
      data-testid="feedback-annotatable"
      data-attachment-id={key()}
      data-attachment-type={props.attachment.type}
    >
      <Present
        when={reference()}
        fallback={
          <img
            src={props.src}
            alt={props.attachment.caption ?? ''}
            width={props.attachment.width}
            height={props.attachment.height}
            draggable={false}
            class="block h-auto max-w-full select-none rounded border border-gray-700 bg-gray-950"
          />
        }
      >
        {frame => (
          <RenderedHtmlFrame src={props.src} title={`Rendered ${label()}`} reference={frame()} />
        )}
      </Present>
      <svg
        ref={surface}
        viewBox="0 0 1 1"
        preserveAspectRatio="none"
        class="absolute inset-0 h-full w-full cursor-crosshair touch-none"
        data-testid="feedback-annotation-surface"
        role="img"
        aria-label={`Annotate ${label()}`}
        onPointerDown={event => {
          const measured = measure(event);
          if (!measured || event.button !== 0) return;
          event.preventDefault();
          surface?.setPointerCapture?.(event.pointerId);
          props.annotation.vm.pointerDown(key(), measured.point, measured.box);
        }}
        onPointerMove={event => {
          const measured = measure(event);
          if (measured && event.buttons !== 0) {
            props.annotation.vm.pointerMove(measured.point, measured.box);
          }
        }}
        onPointerUp={event => {
          const measured = measure(event);
          if (measured) {
            props.annotation.vm.pointerUp(measured.point, measured.box);
          } else {
            props.annotation.vm.pointerUp();
          }
        }}
        onPointerCancel={() => props.annotation.vm.cancelStroke()}
      >
        <For each={entries()}>
          {entry => (
            <Show when={entry.annotation.mark.kind !== 'pin'}>
              <MarkShape mark={entry.annotation.mark} />
            </Show>
          )}
        </For>
        <Present when={draft()}>{mark => <MarkShape mark={mark()} draft />}</Present>
      </svg>
      <For each={entries()}>
        {entry => {
          const mark = entry.annotation.mark;
          return (
            <Present when={mark.kind === 'pin' ? mark : null}>
              {pin => (
                <span
                  class="pointer-events-none absolute flex h-5 w-5 -translate-x-1/2 -translate-y-1/2 items-center justify-center rounded-full bg-amber-500 text-[10px] font-bold text-gray-950 shadow"
                  style={{ left: `${pin().at.x * 100}%`, top: `${pin().at.y * 100}%` }}
                  data-testid="feedback-annotation-pin"
                >
                  {entry.index + 1}
                </span>
              )}
            </Present>
          );
        }}
      </For>
    </div>
  );
};

/** Tool picker plus the list of marks with their anchored comments. */
const AnnotationPanel: Component<{ annotation: AnnotationContext }> = props => {
  const tool = createMemo(() => {
    props.annotation.version();
    return props.annotation.vm.tool;
  });
  const items = createMemo(() => {
    props.annotation.version();
    return [...props.annotation.vm.all];
  });
  return (
    <div class="mt-3 rounded border border-gray-700 p-2" data-testid="feedback-annotation-panel">
      <div class="flex flex-wrap items-center gap-1" role="toolbar" aria-label="Annotation tools">
        <span class="mr-1 text-xs text-gray-400">Mark the design:</span>
        <For each={ANNOTATION_TOOLS}>
          {entry => (
            <button
              type="button"
              aria-pressed={tool() === entry.tool}
              onClick={() => props.annotation.vm.setTool(entry.tool)}
              data-testid={`feedback-annotation-tool-${entry.tool}`}
              class="rounded px-2 py-0.5 text-xs cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
              classList={{
                'bg-amber-500 text-gray-950': tool() === entry.tool,
                'bg-gray-800 text-gray-300 hover:bg-gray-700': tool() !== entry.tool,
              }}
            >
              {entry.label}
            </button>
          )}
        </For>
      </div>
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

/** The full-screen button under an image (the operator, 2026-11-19). */
const FullScreenButton: Component<{ label: string; onClick: () => void }> = props => (
  <button
    type="button"
    class="mt-1 inline-flex cursor-pointer items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-cyan-400 hover:bg-cyan-500/10 hover:text-cyan-300 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
    aria-label={`View ${props.label} full screen`}
    data-testid="feedback-attachment-fullscreen"
    onClick={() => props.onClick()}
  >
    <span aria-hidden="true">⤢</span> Full screen
  </button>
);

const AttachmentList: Component<{
  attachments?: FeedbackAttachment[] | undefined;
  contentUrl?: string | undefined;
  annotation?: AnnotationContext | undefined;
  /** Opens an image in the full-screen viewer. */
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
                src={resolveAttachmentSrc(props.contentUrl, attachment.src)}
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
                  src={resolveAttachmentSrc(props.contentUrl, attachment.src)}
                  annotation={annotation()}
                />
              )}
            </Present>
            <Show when={attachment.type === 'image' && props.onFullScreen}>
              {open => (
                <div>
                  <FullScreenButton
                    label={attachment.caption ?? 'the image'}
                    onClick={() => open()(attachment)}
                  />
                </div>
              )}
            </Show>
            <Show when={attachment.type === 'video'}>
              <video
                controls
                src={resolveAttachmentSrc(props.contentUrl, attachment.src)}
                width={attachment.width}
                height={attachment.height}
                class="max-w-full rounded border border-gray-700 bg-gray-950"
              />
            </Show>
            <Show when={attachment.type === 'url'}>
              <a
                href={resolveAttachmentSrc(props.contentUrl, attachment.src)}
                target="_blank"
                rel="noopener noreferrer"
                class="text-cyan-400 text-sm hover:text-cyan-300 break-all"
              >
                {attachment.caption ?? attachment.src}
              </a>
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
  const [iframeHeight, setIframeHeight] = createSignal(360);
  const [annotationError, setAnnotationError] = createSignal<string | null>(null);
  const [annotationVersion, setAnnotationVersion] = createSignal(0);
  const feedbackType = () => props.feedbackType.toLowerCase().replace('customform', 'custom_form');
  let iframeRef: HTMLIFrameElement | undefined;

  // The request's images (its own, then each option's), viewed full screen in
  // one set the arrows walk.
  const images = createMemo(() =>
    [...(props.attachments ?? []), ...(props.options ?? []).flatMap(o => o.attachments ?? [])]
      .filter(attachment => attachment.type === 'image')
      .map(attachment => ({
        attachment,
        image: {
          src: resolveAttachmentSrc(props.contentUrl, attachment.src),
          caption: attachment.caption,
        } satisfies LightboxImage,
      })),
  );
  const [lightbox, setLightbox] = createSignal<number | null>(null);
  const openFullScreen = (attachment: FeedbackAttachment) => {
    const index = images().findIndex(entry => entry.attachment === attachment);
    setLightbox(index < 0 ? 0 : index);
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

  onMount(() => {
    if (feedbackType() !== 'custom_form' || !props.contentUrl || typeof window === 'undefined') {
      return;
    }
    const handler = createFeedbackMessageHandler({
      expectedOrigin: SANDBOXED_IFRAME_ORIGIN,
      feedbackId: props.feedbackId,
      iframeWindow: () => iframeRef?.contentWindow,
      onReady: () => {
        iframeRef?.contentWindow?.postMessage(
          {
            protocol: FEEDBACK_PROTOCOL,
            version: '1.0.0',
            type: FEEDBACK_PARENT_INIT_TYPE,
            feedbackId: props.feedbackId,
            payload: {
              taskId: props.taskId,
              feedbackId: props.feedbackId,
              locale: navigator.language,
              theme: document.documentElement.dataset['theme'] ?? 'dark',
              context: props.context,
            },
          },
          '*',
        );
      },
      onResize: size => {
        if (size.height && size.height >= 120 && size.height <= 1200) {
          setIframeHeight(size.height);
        }
      },
      onSubmit: response => respond(response),
    });
    window.addEventListener('message', handler);
    onCleanup(() => window.removeEventListener('message', handler));
  });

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
        <Show when={lightbox() !== null && images().length > 0}>
          <ImageLightbox
            images={images().map(entry => entry.image)}
            index={lightbox() ?? 0}
            onIndex={setLightbox}
            onClose={() => setLightbox(null)}
          />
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
          <iframe
            ref={iframeRef}
            src={props.contentUrl}
            title={`Feedback form ${props.feedbackId}`}
            sandbox="allow-scripts"
            style={{ height: `${iframeHeight()}px` }}
            class="mt-3 w-full rounded border border-gray-700 bg-white"
          />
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
            <For each={props.options}>
              {opt => (
                <div class="py-1">
                  <label class="block text-gray-300 text-sm cursor-pointer">
                    <input
                      type="radio"
                      name={`feedback-${props.feedbackId}`}
                      value={opt.id}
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
