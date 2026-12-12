// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The pieces a feedback request's attachments are drawn with, inline in the
 * form and full screen (specs/Agent-Feedback.md § Rich media attachments,
 * § Annotations, § WebUI presentation): rendered HTML laid out at its
 * reference frame and scaled, the annotation surface over an image or a page,
 * and the annotation tools.
 */

import { Component, For, Show, createMemo, createSignal, onCleanup, onMount } from 'solid-js';
import type { Accessor } from 'solid-js';
import type { AnnotationMark } from '@agent-harbor/rest-client';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
import {
  ANNOTATION_TOOLS,
  FeedbackAnnotationVM,
  annotationReferenceSize,
  attachmentAnnotationKey,
  markPoints,
  type PixelBox,
  type PixelPoint,
} from '@agent-harbor/webui-shared/viewmodel/feedback-annotation-vm';

import { Present } from '@agent-harbor/webui-shared/components/common/Present';

export interface FeedbackAttachment {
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

export interface FeedbackOption {
  id: string;
  label: string;
  description?: string;
  attachments?: FeedbackAttachment[];
}

/** Shared state an attachment list needs to let the user annotate attachments. */
export interface AnnotationContext {
  vm: FeedbackAnnotationVM;
  /** Bumped by the VM on every change; read to subscribe to it. */
  version: Accessor<number>;
}

/** Each annotation mark kind's name, as the marks list shows it. */
export const MARK_LABELS: Record<AnnotationMark['kind'], Msg> = {
  pin: t({ ctx: 'annotation mark' })`Comment`,
  freehand: t({ ctx: 'annotation mark' })`Drawing`,
  rectangle: t({ ctx: 'annotation mark' })`Box`,
  ellipse: t({ ctx: 'annotation mark' })`Ellipse`,
  arrow: t({ ctx: 'annotation mark' })`Arrow`,
  strikethrough: t({ ctx: 'annotation mark' })`Strike-through`,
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
    stroke: props.mark.kind === 'strikethrough' ? 'var(--status-error)' : 'var(--status-waiting)',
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
 *
 * `fill`: the frame fills the box its parent gives it (full screen sizes that
 * box to the reference frame's aspect, fitted or at 1:1).
 */
export const RenderedHtmlFrame: Component<{
  src: string;
  title: string;
  reference: PixelBox;
  fill?: boolean;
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
      class="relative overflow-hidden rounded border border-bdr-interactive bg-surface-inset"
      style={
        props.fill
          ? { width: '100%', height: '100%' }
          : {
              width: '100%',
              'max-width': `${props.reference.width}px`,
              'aspect-ratio': `${props.reference.width} / ${props.reference.height}`,
            }
      }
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
        class="pointer-events-none absolute top-0 block border-0"
        // Physical `left` on purpose: the scale's origin is the top-left corner
        // (`0 0`), in either reading direction.
        style={{
          left: '0',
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
 * either, inline or full screen (`fill`: the attachment fills its parent's box).
 */
export const AnnotatableAttachment: Component<{
  attachment: FeedbackAttachment;
  src: string;
  annotation: AnnotationContext;
  fill?: boolean;
}> = props => {
  let surface: SVGSVGElement | undefined;
  const key = () => attachmentAnnotationKey(props.attachment);
  const label = () => props.attachment.caption ?? key();
  const frameTitle = () => {
    const name = label();
    return format(
      t({
        comment: "The rendered page's frame title; name is the attachment's caption or id",
      })`Rendered ${name}`,
    );
  };
  const surfaceLabel = () => {
    const name = label();
    return format(
      t({
        comment: "The drawing surface over an attachment; name is the attachment's caption or id",
      })`Annotate ${name}`,
    );
  };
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
      classList={{
        'inline-block': !reference() && !props.fill,
        block: !!reference() || !!props.fill,
        'h-full w-full': !!props.fill,
      }}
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
            class="block select-none rounded border border-bdr-interactive bg-surface-inset"
            classList={{ 'h-auto max-w-full': !props.fill, 'h-full w-full': !!props.fill }}
          />
        }
      >
        {frame => (
          <RenderedHtmlFrame
            src={props.src}
            title={frameTitle()}
            reference={frame()}
            {...(props.fill ? { fill: true } : {})}
          />
        )}
      </Present>
      <svg
        ref={surface}
        viewBox="0 0 1 1"
        preserveAspectRatio="none"
        class="absolute inset-0 h-full w-full cursor-crosshair touch-none"
        data-testid="feedback-annotation-surface"
        role="img"
        aria-label={surfaceLabel()}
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
                  class="pointer-events-none absolute flex h-5 w-5 -translate-x-1/2 -translate-y-1/2 items-center justify-center rounded-full bg-status-waiting-fill text-[10px] font-bold text-on-waiting shadow"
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

/** The annotation tool picker ("Mark the design: Draw Box Strike Comment"). */
export const AnnotationTools: Component<{
  annotation: AnnotationContext;
  /** The prefix of the buttons' test ids. */
  testIdPrefix?: string;
  class?: string;
}> = props => {
  const tool = createMemo(() => {
    props.annotation.version();
    return props.annotation.vm.tool;
  });
  return (
    <div
      class={`flex flex-wrap items-center gap-2 ${props.class ?? ''}`}
      role="toolbar"
      aria-label={format(t`Annotation tools`)}
    >
      {/* The shared segmented control (one tool at a time); its raw tokens
          follow the lightbox's dark chrome (.overlay-chrome) there. */}
      <span class="text-xs text-[color:var(--text-muted)]">{format(t`Mark the design:`)}</span>
      <div class="segmented">
        <For each={ANNOTATION_TOOLS}>
          {entry => (
            <button
              type="button"
              aria-pressed={tool() === entry.tool}
              onClick={() => props.annotation.vm.setTool(entry.tool)}
              data-testid={`${props.testIdPrefix ?? 'feedback-annotation-tool'}-${entry.tool}`}
              class="segmented-item cursor-pointer"
            >
              {entry.label}
            </button>
          )}
        </For>
      </div>
    </div>
  );
};
