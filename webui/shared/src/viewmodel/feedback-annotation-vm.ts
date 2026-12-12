/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Annotated visual feedback: the coordinate contract, wire validation, and the
 * drawing viewmodel every feedback renderer shares.
 *
 * The normative description is specs/Agent-Feedback.md § "Annotations". In
 * short: a mark is stored in the attachment's OWN coordinate space — fractions
 * of its width and height, quantized onto a 2^-20 grid — never in display
 * pixels, because § "Viewport behaviour" makes the displayed size depend on
 * the viewer's screen. The Rust twin of the helpers here is
 * `AnnotationPoint::{from_pixels,to_pixels}` in
 * crates/ah-rest-api-contract/src/types.rs; the two must agree bit-for-bit,
 * which they do because both use the same IEEE-754 double arithmetic.
 *
 * Nothing in this module touches the DOM, so the WebUI and the editor
 * extensions drive the same code and stay at parity.
 */

import type {
  AnnotationMark,
  AnnotationPoint,
  FeedbackAnnotation,
  FeedbackAttachment,
} from '@agent-harbor/rest-client';

import { format, t, tn } from '../l10n';

/** Reserved response-payload key carrying annotations. */
export const FEEDBACK_ANNOTATIONS_KEY = 'annotations';

/**
 * Steps per unit of the normalized coordinate space (2^20). A power of two
 * makes `normalized -> pixels -> normalized` exact in double precision.
 */
export const ANNOTATION_COORDINATE_RESOLUTION = 2 ** 20;

/** Limits mirrored from the REST contract; the server enforces them too. */
export const MAX_FEEDBACK_ANNOTATIONS = 500;
export const MAX_ANNOTATION_FREEHAND_POINTS = 4096;
export const MAX_ANNOTATION_COMMENT_CHARS = 4000;
export const MAX_ATTACHMENT_ID_CHARS = 256;

/** A size in pixels: an image's natural size or the size it is shown at. */
export interface PixelBox {
  width: number;
  height: number;
}

/** A position in pixels of some {@link PixelBox}. */
export interface PixelPoint {
  x: number;
  y: number;
}

/**
 * Snap a normalized coordinate onto the 2^-20 grid after clamping it into
 * `[0, 1]`. Non-finite input becomes `0` so a malformed pointer event can never
 * put NaN on the wire.
 */
export function quantizeAnnotationCoordinate(value: number): number {
  if (!Number.isFinite(value)) {
    return 0;
  }
  const clamped = Math.min(1, Math.max(0, value));
  return Math.round(clamped * ANNOTATION_COORDINATE_RESOLUTION) / ANNOTATION_COORDINATE_RESOLUTION;
}

function assertUsableBox(box: PixelBox): void {
  if (
    !Number.isFinite(box.width) ||
    !Number.isFinite(box.height) ||
    box.width <= 0 ||
    box.height <= 0
  ) {
    throw new RangeError(
      `Annotation extent must be positive and finite, got ${box.width}x${box.height}`,
    );
  }
}

/**
 * Convert a pixel position inside `box` (where the attachment is drawn) into
 * the attachment's coordinate space. A position past the edge clamps onto it.
 *
 * @throws RangeError when `box` has no usable extent.
 */
export function displayToNormalized(point: PixelPoint, box: PixelBox): AnnotationPoint {
  assertUsableBox(box);
  return {
    x: quantizeAnnotationCoordinate(point.x / box.width),
    y: quantizeAnnotationCoordinate(point.y / box.height),
  };
}

/** Resolve a normalized point to pixels of `box`. */
export function normalizedToPixels(point: AnnotationPoint, box: PixelBox): PixelPoint {
  return { x: point.x * box.width, y: point.y * box.height };
}

/** Every point that defines a mark. */
export function markPoints(mark: AnnotationMark): AnnotationPoint[] {
  switch (mark.kind) {
    case 'pin':
      return [mark.at];
    case 'freehand':
      return mark.points;
    case 'rectangle':
    case 'ellipse':
    case 'arrow':
    case 'strikethrough':
      return [mark.from, mark.to];
  }
}

/**
 * The single location a remark attached to `mark` refers to: a pin's point, an
 * arrow's head, otherwise the centre of the mark's bounding box.
 */
export function anchorPoint(mark: AnnotationMark): AnnotationPoint {
  if (mark.kind === 'pin') {
    return mark.at;
  }
  if (mark.kind === 'arrow') {
    return mark.to;
  }
  const points = markPoints(mark);
  const xs = points.map(point => point.x);
  const ys = points.map(point => point.y);
  return {
    x: (Math.min(...xs) + Math.max(...xs)) / 2,
    y: (Math.min(...ys) + Math.max(...ys)) / 2,
  };
}

/** Re-express a mark in pixels of `box` (for drawing it at that size). */
export function markToPixels(
  mark: AnnotationMark,
  box: PixelBox,
): { kind: AnnotationMark['kind']; points: PixelPoint[] } {
  return { kind: mark.kind, points: markPoints(mark).map(point => normalizedToPixels(point, box)) };
}

/** The key annotations use for an attachment: its `id`, else its `src`. */
export function attachmentAnnotationKey(
  attachment: Pick<FeedbackAttachment, 'id' | 'src'>,
): string {
  return attachment.id ?? attachment.src;
}

/**
 * Whether the user may annotate an attachment. Images and rendered HTML
 * (`url`) are annotatable; a video has no frame a mark could refer to.
 */
export function isAnnotatableAttachment(attachment: Pick<FeedbackAttachment, 'type'>): boolean {
  return attachment.type === 'image' || attachment.type === 'url';
}

/**
 * Reference frame, in CSS pixels, of a rendered-HTML (`url`) attachment that
 * omits a `width` / `height` hint. Mirrors
 * `DEFAULT_RENDERED_HTML_REFERENCE_{WIDTH,HEIGHT}` in the REST contract.
 */
export const DEFAULT_RENDERED_HTML_REFERENCE_SIZE: Readonly<PixelBox> = {
  width: 1280,
  height: 800,
};

/**
 * The reference frame annotations on an attachment are fractions of, when the
 * attachment itself does not define one.
 *
 * Rendered HTML has no intrinsic size: its layout depends on the viewport it
 * is given. specs/Agent-Feedback.md § "Coordinate contract" therefore makes
 * the attachment's `width` x `height` hints its extent (each missing hint
 * falling back to {@link DEFAULT_RENDERED_HTML_REFERENCE_SIZE}), and a
 * renderer lays the page out at exactly that size and scales the result, so
 * no reflow can move content under a mark. Images return `null`: their extent
 * is the image itself.
 */
export function annotationReferenceSize(
  attachment: Pick<FeedbackAttachment, 'type' | 'width' | 'height'>,
): PixelBox | null {
  if (attachment.type !== 'url') {
    return null;
  }
  const usable = (value: number | undefined): value is number =>
    typeof value === 'number' && Number.isFinite(value) && value > 0;
  return {
    width: usable(attachment.width) ? attachment.width : DEFAULT_RENDERED_HTML_REFERENCE_SIZE.width,
    height: usable(attachment.height)
      ? attachment.height
      : DEFAULT_RENDERED_HTML_REFERENCE_SIZE.height,
  };
}

// ---------------------------------------------------------------------------
// Wire validation
// ---------------------------------------------------------------------------

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function hasOnlyKeys(record: Record<string, unknown>, allowed: readonly string[]): boolean {
  return Object.keys(record).every(key => allowed.includes(key));
}

function parsePoint(value: unknown): AnnotationPoint | null {
  if (!isRecord(value) || !hasOnlyKeys(value, ['x', 'y'])) {
    return null;
  }
  const { x, y } = value;
  if (typeof x !== 'number' || typeof y !== 'number') {
    return null;
  }
  if (!Number.isFinite(x) || !Number.isFinite(y) || x < 0 || x > 1 || y < 0 || y > 1) {
    return null;
  }
  return { x, y };
}

function parseMark(value: unknown): AnnotationMark | null {
  if (!isRecord(value)) {
    return null;
  }
  switch (value['kind']) {
    case 'pin': {
      if (!hasOnlyKeys(value, ['kind', 'at'])) {
        return null;
      }
      const at = parsePoint(value['at']);
      return at ? { kind: 'pin', at } : null;
    }
    case 'freehand': {
      const raw = value['points'];
      if (!hasOnlyKeys(value, ['kind', 'points']) || !Array.isArray(raw)) {
        return null;
      }
      if (raw.length < 2 || raw.length > MAX_ANNOTATION_FREEHAND_POINTS) {
        return null;
      }
      const points: AnnotationPoint[] = [];
      for (const item of raw) {
        const point = parsePoint(item);
        if (!point) {
          return null;
        }
        points.push(point);
      }
      return { kind: 'freehand', points };
    }
    case 'rectangle':
    case 'ellipse':
    case 'arrow':
    case 'strikethrough': {
      if (!hasOnlyKeys(value, ['kind', 'from', 'to'])) {
        return null;
      }
      const from = parsePoint(value['from']);
      const to = parsePoint(value['to']);
      return from && to ? { kind: value['kind'], from, to } : null;
    }
    default:
      // Unknown kinds — including any attempt to return a picture of the
      // feedback — are not annotations.
      return null;
  }
}

function parseAnnotation(value: unknown): FeedbackAnnotation | null {
  if (
    !isRecord(value) ||
    !hasOnlyKeys(value, ['attachmentId', 'mark', 'comment', 'optionId', 'sourceCapture'])
  ) {
    return null;
  }
  const attachmentId = value['attachmentId'];
  if (
    typeof attachmentId !== 'string' ||
    attachmentId.trim() === '' ||
    attachmentId.length > MAX_ATTACHMENT_ID_CHARS
  ) {
    return null;
  }
  const mark = parseMark(value['mark']);
  if (!mark) {
    return null;
  }
  const annotation: FeedbackAnnotation = { attachmentId, mark };
  const comment = value['comment'];
  if (comment !== undefined) {
    if (typeof comment !== 'string' || comment.length > MAX_ANNOTATION_COMMENT_CHARS) {
      return null;
    }
    annotation.comment = comment;
  }
  const optionId = value['optionId'];
  if (optionId !== undefined) {
    if (typeof optionId !== 'string') {
      return null;
    }
    annotation.optionId = optionId;
  }
  const sourceCapture = value['sourceCapture'];
  if (sourceCapture !== undefined) {
    // The server resolves this from the annotated mockup (Design-First M3);
    // a client may echo it, in exactly this shape and nothing else.
    if (
      !isRecord(sourceCapture) ||
      !hasOnlyKeys(sourceCapture, ['screen', 'src']) ||
      typeof sourceCapture['screen'] !== 'string' ||
      typeof sourceCapture['src'] !== 'string'
    ) {
      return null;
    }
    annotation.sourceCapture = { screen: sourceCapture['screen'], src: sourceCapture['src'] };
  }
  return annotation;
}

/**
 * Strictly parse a list of annotations from untrusted input (an iframe
 * message, a stored response). Returns `null` when anything is malformed,
 * never a partially-parsed list: dropping one mark silently would deliver a
 * remark without its subject.
 */
export function parseFeedbackAnnotations(value: unknown): FeedbackAnnotation[] | null {
  if (!Array.isArray(value) || value.length > MAX_FEEDBACK_ANNOTATIONS) {
    return null;
  }
  const annotations: FeedbackAnnotation[] = [];
  for (const item of value) {
    const annotation = parseAnnotation(item);
    if (!annotation) {
      return null;
    }
    annotations.push(annotation);
  }
  return annotations;
}

/**
 * The annotations a response payload carries. A payload without the reserved
 * key (or that is not an object) carries none; a malformed key yields `null`.
 */
export function annotationsFromResponse(response: unknown): FeedbackAnnotation[] | null {
  if (!isRecord(response) || !(FEEDBACK_ANNOTATIONS_KEY in response)) {
    return [];
  }
  return parseFeedbackAnnotations(response[FEEDBACK_ANNOTATIONS_KEY]);
}

/** Result of {@link appendAnnotationsToResponse}. */
export type AnnotatedResponse = { ok: true; response: unknown } | { ok: false; error: string };

/**
 * Append `extra` annotations to whatever `response.annotations` already holds,
 * producing the payload a renderer submits. With nothing to add the response
 * is returned unchanged; annotations require an object payload.
 */
export function appendAnnotationsToResponse(
  response: unknown,
  extra: readonly FeedbackAnnotation[],
): AnnotatedResponse {
  if (extra.length === 0) {
    return { ok: true, response };
  }
  if (!isRecord(response)) {
    return { ok: false, error: format(t`Annotations require a JSON object response payload`) };
  }
  const existing = annotationsFromResponse(response);
  if (existing === null) {
    return {
      ok: false,
      error: format(
        t({
          comment:
            'response.annotations is a field name of the response payload; keep it unchanged.',
        })`response.annotations is malformed`,
      ),
    };
  }
  const merged = [...existing, ...extra];
  if (merged.length > MAX_FEEDBACK_ANNOTATIONS) {
    const max = MAX_FEEDBACK_ANNOTATIONS;
    return {
      ok: false,
      error: format(
        tn(
          'A response may carry at most {$max} annotation',
          'A response may carry at most {$max} annotations',
          { max },
          { comment: 'max: the largest number of annotations one response may carry.' },
        ),
      ),
    };
  }
  return { ok: true, response: { ...response, [FEEDBACK_ANNOTATIONS_KEY]: merged } };
}

// ---------------------------------------------------------------------------
// Drawing viewmodel
// ---------------------------------------------------------------------------

/** The drawing tools a renderer offers. */
export type AnnotationTool = 'freehand' | 'rectangle' | 'strikethrough' | 'pin';

/** The tools with their labels; each label is a getter, formatted when read. */
export const ANNOTATION_TOOLS: readonly { tool: AnnotationTool; label: string }[] = [
  {
    tool: 'freehand',
    get label() {
      return format(t({ ctx: 'annotation tool' })`Draw`);
    },
  },
  {
    tool: 'rectangle',
    get label() {
      return format(t({ ctx: 'annotation tool' })`Box`);
    },
  },
  {
    tool: 'strikethrough',
    get label() {
      return format(t({ ctx: 'annotation tool' })`Strike`);
    },
  },
  {
    tool: 'pin',
    get label() {
      return format(t({ ctx: 'annotation tool' })`Comment`);
    },
  },
];

interface DraftStroke {
  attachmentId: string;
  tool: Exclude<AnnotationTool, 'pin'>;
  points: AnnotationPoint[];
}

/** One stored annotation together with its position in the list. */
export interface IndexedAnnotation {
  index: number;
  annotation: FeedbackAnnotation;
}

function samePoint(a: AnnotationPoint, b: AnnotationPoint): boolean {
  return a.x === b.x && a.y === b.y;
}

function draftToMark(draft: DraftStroke): AnnotationMark | null {
  const first = draft.points[0];
  const last = draft.points[draft.points.length - 1];
  if (!first || !last) {
    return null;
  }
  switch (draft.tool) {
    case 'freehand':
      return draft.points.length >= 2 ? { kind: 'freehand', points: [...draft.points] } : null;
    case 'rectangle':
      return samePoint(first, last) ? null : { kind: 'rectangle', from: first, to: last };
    case 'strikethrough':
      return samePoint(first, last) ? null : { kind: 'strikethrough', from: first, to: last };
  }
}

/**
 * Collects the user's marks across every attachment of one feedback request.
 *
 * Pointer input arrives in display pixels together with the box the
 * attachment is currently drawn in; the VM converts at the boundary, so
 * nothing it stores depends on the display size. `onChange` lets a reactive
 * view re-render without the VM knowing which framework drives it.
 */
export class FeedbackAnnotationVM {
  private annotations: FeedbackAnnotation[] = [];
  private draft: DraftStroke | null = null;
  private currentTool: AnnotationTool = 'freehand';

  constructor(private readonly onChange?: () => void) {}

  private changed(): void {
    this.onChange?.();
  }

  get tool(): AnnotationTool {
    return this.currentTool;
  }

  setTool(tool: AnnotationTool): void {
    this.currentTool = tool;
    this.draft = null;
    this.changed();
  }

  /** All committed annotations, in the order they were made. */
  get all(): readonly FeedbackAnnotation[] {
    return this.annotations;
  }

  /** Committed annotations on one attachment, with their list positions. */
  forAttachment(attachmentId: string): IndexedAnnotation[] {
    return this.annotations
      .map((annotation, index) => ({ index, annotation }))
      .filter(entry => entry.annotation.attachmentId === attachmentId);
  }

  /** The mark currently being drawn on `attachmentId`, if any. */
  draftFor(attachmentId: string): AnnotationMark | null {
    if (!this.draft || this.draft.attachmentId !== attachmentId) {
      return null;
    }
    const mark = draftToMark(this.draft);
    if (mark) {
      return mark;
    }
    const only = this.draft.points[0];
    return only ? { kind: 'pin', at: only } : null;
  }

  /**
   * Start a mark at a display position. With the pin tool the mark is
   * complete immediately: a pin is a point.
   */
  pointerDown(attachmentId: string, point: PixelPoint, box: PixelBox): void {
    const at = displayToNormalized(point, box);
    if (this.currentTool === 'pin') {
      this.commit({ attachmentId, mark: { kind: 'pin', at } });
      return;
    }
    this.draft = { attachmentId, tool: this.currentTool, points: [at] };
    this.changed();
  }

  /** Extend the mark being drawn. Ignored when no mark is in progress. */
  pointerMove(point: PixelPoint, box: PixelBox): void {
    if (!this.draft) {
      return;
    }
    const next = displayToNormalized(point, box);
    const points = this.draft.points;
    const last = points[points.length - 1];
    if (last && samePoint(last, next)) {
      return;
    }
    if (this.draft.tool === 'freehand') {
      if (points.length >= MAX_ANNOTATION_FREEHAND_POINTS) {
        return;
      }
      points.push(next);
    } else {
      // Two-point marks keep their anchor corner and track the pointer.
      this.draft.points = [points[0] ?? next, next];
    }
    this.changed();
  }

  /**
   * Finish the mark being drawn. A mark with no extent (a click without a
   * drag) is discarded rather than stored as a degenerate shape.
   */
  pointerUp(point?: PixelPoint, box?: PixelBox): void {
    if (!this.draft) {
      return;
    }
    if (point && box) {
      this.pointerMove(point, box);
    }
    const draft = this.draft;
    this.draft = null;
    const mark = draftToMark(draft);
    if (mark) {
      this.commit({ attachmentId: draft.attachmentId, mark });
    } else {
      this.changed();
    }
  }

  /** Abandon the mark being drawn. */
  cancelStroke(): void {
    if (this.draft) {
      this.draft = null;
      this.changed();
    }
  }

  private commit(annotation: FeedbackAnnotation): void {
    if (this.annotations.length >= MAX_FEEDBACK_ANNOTATIONS) {
      return;
    }
    this.annotations = [...this.annotations, annotation];
    this.changed();
  }

  /** Anchor a comment to the annotation at `index` (empty text removes it). */
  setComment(index: number, comment: string): void {
    const current = this.annotations[index];
    if (!current) {
      return;
    }
    const text = comment.slice(0, MAX_ANNOTATION_COMMENT_CHARS);
    const { comment: _previous, ...rest } = current;
    const next: FeedbackAnnotation = text.trim() === '' ? rest : { ...rest, comment: text };
    this.annotations = this.annotations.map((annotation, i) => (i === index ? next : annotation));
    this.changed();
  }

  /** Delete the annotation at `index`. */
  remove(index: number): void {
    if (index < 0 || index >= this.annotations.length) {
      return;
    }
    this.annotations = this.annotations.filter((_, i) => i !== index);
    this.changed();
  }

  /** Delete every annotation. */
  clear(): void {
    this.annotations = [];
    this.draft = null;
    this.changed();
  }

  /**
   * The annotations on one attachment, re-expressed in pixels of `box` — the
   * size the attachment is drawn at now. This is the whole re-render story:
   * stored geometry never changes, only this projection does.
   */
  renderAt(
    attachmentId: string,
    box: PixelBox,
  ): { kind: AnnotationMark['kind']; points: PixelPoint[]; comment?: string }[] {
    return this.forAttachment(attachmentId).map(({ annotation }) => ({
      ...markToPixels(annotation.mark, box),
      ...(annotation.comment !== undefined ? { comment: annotation.comment } : {}),
    }));
  }

  /** The annotations as submitted on the wire (comments trimmed of blanks). */
  toWire(): FeedbackAnnotation[] {
    return this.annotations.map(annotation => {
      const { comment, ...rest } = annotation;
      return comment !== undefined && comment.trim() !== '' ? { ...rest, comment } : { ...rest };
    });
  }
}
