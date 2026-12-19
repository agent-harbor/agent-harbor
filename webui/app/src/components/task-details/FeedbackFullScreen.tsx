// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Full screen for everything a feedback request presents
 * (specs/Agent-Feedback.md § WebUI presentation; TDP-AREQ22 amended
 * 2026-11-19, later): each image, video and rendered page of the question or
 * of an option, and the `custom_form` itself, which stays interactive and can
 * submit from here.
 *
 * - `←` / `→` and the on-screen arrows move through the request's items, with
 *   the item's caption and, for an option's, the option's label; `Escape`
 *   closes and returns the focus to what opened it.
 * - Each item is laid out at its reference size and scaled to fit, with a 1:1
 *   toggle (scrolling shows the rest at 1:1).
 * - A variant comparison also shows two or three candidates side by side at
 *   one scale, and a candidate can be chosen here, which sets the form's
 *   `selectedOptions` choice.
 * - Annotations are drawn here as inline, on the same marks.
 *
 * The same sandbox, CSP and postMessage origin checks as inline: the frames
 * are the same components.
 */

import {
  For,
  Show,
  createMemo,
  createSignal,
  onCleanup,
  onMount,
  untrack,
  type JSX,
} from 'solid-js';
import { Portal } from 'solid-js/web';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';

import {
  SIDE_BY_SIDE_MAX,
  fitScale,
  type PresentedItem,
  type VariantCandidate,
} from '@agent-harbor/webui-shared/viewmodel/feedback-presentation-vm';
import {
  AnnotatableAttachment,
  AnnotationTools,
  RenderedHtmlFrame,
  type AnnotationContext,
  type FeedbackAttachment,
} from './feedback-attachments';

type Item = PresentedItem<FeedbackAttachment>;
type Box = { width: number; height: number };

/** The stage's padding around the item, each side. */
const STAGE_PADDING_PX = 24;
/**
 * The stage's left and right padding: room for the ‹ › discs (32 px, 12 px
 * in from the edge) beside the item, so they never straddle its edge.
 */
const STAGE_GUTTER_PX = 56;
/** The candidate's label row above it in side-by-side. */
const CANDIDATE_HEADER_PX = 36;
const CANDIDATE_GAP_PX = 16;

export interface FeedbackFullScreenProps {
  /** The request's question, the viewer's accessible name. */
  title: string;
  items: readonly Item[];
  /** The item shown. */
  index: number;
  onIndex: (index: number) => void;
  onClose: () => void;
  /** The request's annotations, when its attachments can be annotated. */
  annotation?: AnnotationContext | undefined;
  /** A variant comparison's candidates (none: no side-by-side). */
  candidates?: readonly VariantCandidate<FeedbackAttachment>[];
  /** Opens in side-by-side. */
  sideBySide?: boolean;
  /** The option chosen in the form. */
  selectedOption?: string | null;
  /** Chooses a candidate, as the form's radio does. */
  onChoose?: (optionId: string) => void;
  /** Sends the chosen option (the form's Submit). */
  onSendChoice?: () => void;
  /** The `custom_form`, laid out at `reference` and scaled to `box`. */
  form?: (fit: { reference: Box; box: Box }) => JSX.Element;
}

const isTyping = (target: EventTarget | null): boolean => {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName.toLowerCase();
  return tag === 'input' || tag === 'textarea' || tag === 'select' || target.isContentEditable;
};

// The viewer is dark in both themes (POP-28): its controls use the fixed
// overlay tokens, never the theme's (the light theme's remapped gray and cyan
// classes would draw them dark on dark).
const controlShape =
  'inline-flex h-7 cursor-pointer items-center gap-1 rounded-md border px-2 text-xs transition-colors focus-ring disabled:cursor-not-allowed disabled:opacity-40';
/** A control of the viewer's bar: at rest, pressed (on) or the primary action. */
const control = (tone: 'rest' | 'on' | 'primary' = 'rest') =>
  `${controlShape} ${
    tone === 'on'
      ? 'border-overlay-accent bg-overlay-accent/25 font-semibold text-overlay-heading hover:bg-overlay-accent/35'
      : tone === 'primary'
        ? 'border-overlay-accent bg-overlay-accent font-semibold text-overlay-accent-text hover:bg-overlay-accent/85'
        : 'border-overlay-border bg-overlay-control text-overlay-text hover:bg-overlay-control-hover hover:text-overlay-heading'
  }`;
// The ‹ › discs mirror in a locale written right to left (previous at the start edge).
const navButton =
  'absolute top-1/2 z-10 rtl:-scale-x-100 flex h-8 w-8 -translate-y-1/2 cursor-pointer items-center justify-center rounded-full border border-overlay-border bg-overlay-nav text-xl leading-none text-overlay-heading transition-colors hover:bg-overlay-control-hover focus-ring';

export function FeedbackFullScreen(props: FeedbackFullScreenProps): JSX.Element {
  const count = () => props.items.length;
  const current = () => props.items[props.index];
  const candidates = () => props.candidates ?? [];
  const [side, setSide] = createSignal(props.sideBySide === true && candidates().length >= 2);
  const [sideStart, setSideStart] = createSignal(0);
  const [actualSize, setActualSize] = createSignal(false);
  const [stageBox, setStageBox] = createSignal<Box>({ width: 0, height: 0 });
  // Natural sizes learnt when an item without size hints loads.
  const [natural, setNatural] = createSignal<Record<string, Box>>({});
  let stage: HTMLDivElement | undefined;
  let dialog: HTMLDivElement | undefined;

  const shownCandidates = createMemo(() => {
    const all = candidates();
    const start = Math.min(sideStart(), Math.max(0, all.length - SIDE_BY_SIDE_MAX));
    return all.slice(start, start + SIDE_BY_SIDE_MAX);
  });

  const step = (delta: number) => {
    if (side()) {
      const max = Math.max(0, candidates().length - SIDE_BY_SIDE_MAX);
      setSideStart(start => Math.min(max, Math.max(0, start + delta)));
      return;
    }
    if (count() < 2) return;
    props.onIndex((props.index + delta + count()) % count());
  };

  onMount(() => {
    const previous = document.activeElement as HTMLElement | null;
    // The dialog itself takes the focus (Esc and the arrows work at once,
    // Tab reaches the first tool), so no control opens with a focus ring.
    dialog?.focus();
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        props.onClose();
      } else if (
        (event.key === 'ArrowRight' || event.key === 'ArrowLeft') &&
        !isTyping(event.target)
      ) {
        event.preventDefault();
        event.stopPropagation();
        step(event.key === 'ArrowRight' ? 1 : -1);
      }
    };
    // Capture: the viewer answers before the page's own Escape and arrows.
    document.addEventListener('keydown', onKey, true);
    const measure = () => {
      if (!stage) return;
      setStageBox({
        width: Math.max(0, stage.clientWidth - STAGE_GUTTER_PX * 2),
        height: Math.max(0, stage.clientHeight - STAGE_PADDING_PX * 2),
      });
    };
    measure();
    let observer: ResizeObserver | undefined;
    if (typeof ResizeObserver !== 'undefined' && stage) {
      observer = new ResizeObserver(measure);
      observer.observe(stage);
    }
    onCleanup(() => {
      document.removeEventListener('keydown', onKey, true);
      observer?.disconnect();
      previous?.focus?.();
    });
  });

  /** The size an item is laid out at before scaling. */
  const naturalSize = (item: Item): Box | undefined => item.reference ?? natural()[item.key];
  const learn = (item: Item, width: number, height: number) => {
    if (item.reference || width <= 0 || height <= 0) return;
    setNatural(sizes => (sizes[item.key] ? sizes : { ...sizes, [item.key]: { width, height } }));
  };
  /** The box an item is drawn in: fitted into `room`, or at 1:1. */
  const boxFor = (item: Item, room: Box, scaleOverride?: number): Box | undefined => {
    const size = naturalSize(item);
    if (!size) return undefined;
    const scale = scaleOverride ?? (actualSize() ? 1 : fitScale(size, room));
    return { width: Math.round(size.width * scale), height: Math.round(size.height * scale) };
  };

  const annotatable = (item: Item) =>
    !!props.annotation && !!item.attachment && (item.kind === 'image' || item.kind === 'url');

  /**
   * One item, drawn in `box` (or, before its size is known, as large as `room`
   * allows). Built once per item: sizes are read reactively inside, so a
   * resize or the 1:1 toggle never reloads a page or a form.
   */
  const renderItem = (item: Item, box: () => Box | undefined, room: () => Box): JSX.Element =>
    untrack(() => {
      const style = (): JSX.CSSProperties => {
        const size = box();
        return size
          ? { width: `${size.width}px`, height: `${size.height}px` }
          : { 'max-width': `${room().width}px`, 'max-height': `${room().height}px` };
      };
      if (item.kind === 'form') {
        const reference = item.reference ?? { width: 1280, height: 800 };
        return (
          props.form?.({
            reference,
            get box() {
              return box() ?? room();
            },
          }) ?? null
        );
      }
      if (item.kind === 'video') {
        return (
          <video
            controls
            src={item.src}
            class="block flex-none rounded bg-black"
            style={style()}
            onLoadedMetadata={event =>
              learn(item, event.currentTarget.videoWidth, event.currentTarget.videoHeight)
            }
            data-testid="feedback-fullscreen-video"
          />
        );
      }
      if (annotatable(item)) {
        return (
          <div class="flex-none" style={style()} data-testid="feedback-fullscreen-annotatable">
            <AnnotatableAttachment
              attachment={item.attachment!}
              src={item.src}
              annotation={props.annotation!}
              fill
            />
          </div>
        );
      }
      if (item.kind === 'url' && item.reference) {
        return (
          <div class="flex-none" style={style()}>
            <RenderedHtmlFrame
              src={item.src}
              title={item.caption ?? item.src}
              reference={item.reference}
              fill
            />
          </div>
        );
      }
      return (
        <img
          src={item.src}
          alt={item.caption ?? ''}
          class="block flex-none object-contain drop-shadow-2xl"
          style={style()}
          onLoad={event =>
            learn(item, event.currentTarget.naturalWidth, event.currentTarget.naturalHeight)
          }
          data-testid="feedback-fullscreen-image"
        />
      );
    });

  // Side by side: every candidate at one scale, the largest that fits them all.
  const candidateRoom = (): Box => {
    const n = Math.max(1, shownCandidates().length);
    return {
      width: Math.max(0, (stageBox().width - CANDIDATE_GAP_PX * (n - 1)) / n),
      height: Math.max(0, stageBox().height - CANDIDATE_HEADER_PX),
    };
  };
  const candidateScale = createMemo(() => {
    if (actualSize()) return 1;
    const room = candidateRoom();
    const scales = shownCandidates()
      .map(candidate => naturalSize(candidate.item))
      .filter((size): size is Box => !!size)
      .map(size => fitScale(size, room));
    return scales.length ? Math.min(...scales) : 1;
  });

  const chooseButton = (optionId: string, label: string, testId: string) => (
    <button
      type="button"
      class={control(props.selectedOption === optionId ? 'on' : 'rest')}
      aria-pressed={props.selectedOption === optionId}
      data-testid={testId}
      data-option-id={optionId}
      onClick={() => props.onChoose?.(optionId)}
    >
      {props.selectedOption === optionId ? (
        <>
          ✓{' '}
          {format(
            t({
              comment: "The chosen candidate; label is the option's label, written by the agent",
            })`Chosen: ${label}`,
          )}
        </>
      ) : (
        format(
          t({
            comment: "Chooses a candidate; label is the option's label, written by the agent",
          })`Choose ${label}`,
        )
      )}
    </button>
  );

  return (
    <Portal>
      <div
        ref={dialog}
        tabindex="-1"
        class="fixed inset-0 z-[70] flex flex-col bg-overlay-scrim text-overlay-text outline-none"
        role="dialog"
        aria-modal="true"
        aria-label={(() => {
          const question = props.title;
          return format(
            t({
              comment: "The full-screen viewer's name; question is the agent's question",
            })`Full screen: ${question}`,
          );
        })()}
        data-testid="feedback-fullscreen"
        data-mode={side() ? 'side-by-side' : 'single'}
      >
        {/* The overlay covers the window's top bar, so its toolbar is the
            title bar: in the desktop app it leaves room for the window
            controls at either end, is at least the overlay's height (so its
            row is centred on them) and is the drag area (WUI-SH-9). The
            controls sit at physical edges (app.css: the inset "start" is the
            left edge), so a right-to-left page swaps the two insets. */}
        <div class="overlay-chrome window-titlebar flex flex-none flex-wrap items-center gap-2 border-b border-overlay-divider bg-overlay-bar px-4 py-2 window-inset:min-h-[var(--window-titlebar-height)] window-inset:ps-[max(var(--window-controls-inset-start),1rem)] window-inset:pe-[max(var(--window-controls-inset-end),1rem)] rtl:window-inset:ps-[max(var(--window-controls-inset-end),1rem)] rtl:window-inset:pe-[max(var(--window-controls-inset-start),1rem)]">
          <div class="me-auto flex min-w-0 items-baseline gap-2 text-sm">
            <Show
              when={!side()}
              fallback={
                <span data-testid="feedback-fullscreen-position">
                  {(() => {
                    const count = candidates().length;
                    const shown = shownCandidates().length;
                    return format(
                      tn(
                        'Side by side: {$shown} of {$count} candidate',
                        'Side by side: {$shown} of {$count} candidates',
                        { count, shown },
                      ),
                    );
                  })()}
                </span>
              }
            >
              <span
                class="flex-none tabular-nums text-overlay-text-muted"
                data-testid="feedback-fullscreen-position"
              >
                {props.index + 1} / {count()}
              </span>
              <Show when={current()?.optionLabel}>
                {label => (
                  <span
                    class="flex-none font-semibold text-overlay-heading"
                    data-testid="feedback-fullscreen-option"
                    dir="auto"
                  >
                    {label()}
                  </span>
                )}
              </Show>
              <Show when={current()?.caption}>
                {caption => (
                  <span
                    class="min-w-0 truncate text-overlay-text"
                    data-testid="feedback-fullscreen-caption"
                    dir="auto"
                  >
                    {caption()}
                  </span>
                )}
              </Show>
            </Show>
          </div>
          <Show when={props.annotation && (side() || (current() && annotatable(current()!)))}>
            <AnnotationTools
              annotation={props.annotation!}
              testIdPrefix="feedback-fullscreen-tool"
              class="me-2"
            />
          </Show>
          <Show when={candidates().length >= 2}>
            <button
              type="button"
              class={control(side() ? 'on' : 'rest')}
              aria-pressed={side()}
              data-testid="feedback-fullscreen-side-by-side"
              onClick={() => setSide(value => !value)}
            >
              {format(t`Side by side`)}
            </button>
          </Show>
          <button
            type="button"
            class={control(actualSize() ? 'on' : 'rest')}
            aria-pressed={actualSize()}
            title={
              actualSize() ? format(t`Fit to the screen`) : format(t`Show at its own size (1:1)`)
            }
            data-testid="feedback-fullscreen-scale"
            onClick={() => setActualSize(value => !value)}
          >
            {actualSize() ? format(t({ ctx: 'scale' })`Fit`) : '1:1'}
          </button>
          <Show when={!side() && current()?.optionId && props.onChoose}>
            {chooseButton(
              current()!.optionId!,
              current()!.optionLabel ?? current()!.optionId!,
              'feedback-fullscreen-choose',
            )}
          </Show>
          <Show when={props.selectedOption && props.onSendChoice}>
            <button
              type="button"
              class={control('primary')}
              data-testid="feedback-fullscreen-send"
              onClick={() => props.onSendChoice?.()}
            >
              {format(t`Submit`)}
            </button>
          </Show>
          <button
            type="button"
            class={control()}
            aria-label={format(t`Close full screen`)}
            data-testid="feedback-fullscreen-close"
            onClick={() => props.onClose()}
          >
            ✕
          </button>
        </div>
        <div class="relative min-h-0 flex-1">
          <div
            ref={stage}
            class="absolute inset-0 flex overflow-auto"
            style={{ padding: `${STAGE_PADDING_PX}px ${STAGE_GUTTER_PX}px` }}
            data-testid="feedback-fullscreen-stage"
            data-scale={actualSize() ? '1:1' : 'fit'}
          >
            <Show
              when={!side()}
              fallback={
                <div
                  class="m-auto flex flex-none items-start"
                  style={{ gap: `${CANDIDATE_GAP_PX}px` }}
                >
                  <For each={shownCandidates()}>
                    {candidate => (
                      <div
                        class="flex flex-none flex-col items-center"
                        data-testid="feedback-fullscreen-candidate"
                        data-option-id={candidate.optionId}
                      >
                        <div
                          class="flex items-center gap-2 text-sm"
                          style={{ height: `${CANDIDATE_HEADER_PX}px` }}
                        >
                          <span class="font-semibold text-overlay-heading" dir="auto">
                            {candidate.label}
                          </span>
                          <Show when={props.onChoose}>
                            {chooseButton(
                              candidate.optionId,
                              candidate.label,
                              'feedback-fullscreen-candidate-choose',
                            )}
                          </Show>
                        </div>
                        {renderItem(
                          candidate.item,
                          () => boxFor(candidate.item, candidateRoom(), candidateScale()),
                          candidateRoom,
                        )}
                      </div>
                    )}
                  </For>
                </div>
              }
            >
              <Show when={current()} keyed>
                {item => (
                  <div
                    class="m-auto flex flex-none"
                    data-testid="feedback-fullscreen-item"
                    data-kind={item.kind}
                  >
                    {renderItem(item, () => boxFor(item, stageBox()), stageBox)}
                  </div>
                )}
              </Show>
            </Show>
          </div>
          <Show when={side() ? candidates().length > SIDE_BY_SIDE_MAX : count() > 1}>
            <button
              type="button"
              class={`${navButton} start-3`}
              aria-label={side() ? format(t`Earlier candidates`) : format(t`Previous item`)}
              data-testid="feedback-fullscreen-prev"
              onClick={() => step(-1)}
            >
              ‹
            </button>
            <button
              type="button"
              class={`${navButton} end-3`}
              aria-label={side() ? format(t`Later candidates`) : format(t`Next item`)}
              data-testid="feedback-fullscreen-next"
              onClick={() => step(1)}
            >
              ›
            </button>
          </Show>
        </div>
      </div>
    </Portal>
  );
}

export default FeedbackFullScreen;
