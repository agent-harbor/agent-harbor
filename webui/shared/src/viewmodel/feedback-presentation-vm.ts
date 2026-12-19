/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What a feedback request presents, in the order full screen walks it
 * (specs/Agent-Feedback.md § WebUI presentation): the `custom_form` page
 * itself, then the request's own attachments, then each option's, every item
 * with its caption and, for an option's, the option's label. A variant
 * comparison (§ Variant comparison: an `options` request whose options carry
 * their own visual attachments) also offers its candidates side by side.
 */

import { format, t } from '../l10n';
import { annotationReferenceSize } from './feedback-annotation-vm';

/** An attachment as the request carries it (`MediaAttachment`). */
export interface PresentedAttachment {
  id?: string;
  type: 'image' | 'video' | 'url';
  src: string;
  width?: number;
  height?: number;
  caption?: string;
}

export interface PresentedRequest<A extends PresentedAttachment = PresentedAttachment> {
  type: string;
  /** The request's content directory URL (`links.content`). */
  contentUrl?: string | undefined;
  attachments?: readonly A[] | undefined;
  options?:
    | readonly { id: string; label: string; attachments?: readonly A[] | undefined }[]
    | undefined;
}

/** One item full screen shows. */
export interface PresentedItem<A extends PresentedAttachment = PresentedAttachment> {
  /** Stable within the request. */
  key: string;
  kind: 'image' | 'video' | 'url' | 'form';
  /** The URL to load (resolved against the content directory). */
  src: string;
  caption?: string | undefined;
  /** The option that owns the attachment, and its label. */
  optionId?: string | undefined;
  optionLabel?: string | undefined;
  /** The attachment itself (absent for the form). */
  attachment?: A | undefined;
  /**
   * The size the item is laid out at before it is scaled to fit: a `url`'s
   * reference frame, an image's or a video's size hints, the form's frame.
   * Absent: the item's natural size, once it loads.
   */
  reference?: { width: number; height: number } | undefined;
}

/** The reference frame a `custom_form` page is laid out at in full screen (the HTML default). */
export const FORM_REFERENCE_SIZE = { width: 1280, height: 800 } as const;

/**
 * An attachment's `src` resolved against the request's content directory:
 * absolute URLs (`https:`, `data:`, `blob:`) as they are, relative paths
 * under `contentUrl`.
 */
export function resolveFeedbackContentSrc(contentUrl: string | undefined, src: string): string {
  if (/^(https?:|data:|blob:)/i.test(src) || !contentUrl) {
    return src;
  }
  const base = contentUrl.endsWith('/') ? contentUrl : `${contentUrl}/`;
  return `${base}${src.replace(/^\/+/, '')}`;
}

function sizeHint(attachment: PresentedAttachment): { width: number; height: number } | undefined {
  const reference = annotationReferenceSize(attachment);
  if (reference) return reference;
  const usable = (value: number | undefined): value is number =>
    typeof value === 'number' && Number.isFinite(value) && value > 0;
  return usable(attachment.width) && usable(attachment.height)
    ? { width: attachment.width, height: attachment.height }
    : undefined;
}

function attachmentItem<A extends PresentedAttachment>(
  request: PresentedRequest<A>,
  attachment: A,
  key: string,
  option?: { id: string; label: string },
): PresentedItem<A> {
  return {
    key,
    kind: attachment.type,
    src: resolveFeedbackContentSrc(request.contentUrl, attachment.src),
    caption: attachment.caption,
    optionId: option?.id,
    optionLabel: option?.label,
    attachment,
    reference: sizeHint(attachment),
  };
}

/** Every item of `request`, in the order `←` and `→` walk them. */
export function feedbackPresentedItems<A extends PresentedAttachment>(
  request: PresentedRequest<A>,
): PresentedItem<A>[] {
  const items: PresentedItem<A>[] = [];
  if (request.type === 'custom_form' && request.contentUrl) {
    items.push({
      key: 'form',
      kind: 'form',
      src: request.contentUrl,
      caption: format(t`The agent’s form`),
      reference: { ...FORM_REFERENCE_SIZE },
    });
  }
  (request.attachments ?? []).forEach((attachment, index) =>
    items.push(attachmentItem(request, attachment, attachment.id ?? `attachment-${index}`)),
  );
  for (const option of request.options ?? []) {
    (option.attachments ?? []).forEach((attachment, index) =>
      items.push(
        attachmentItem(
          request,
          attachment,
          attachment.id ?? `option-${option.id}-${index}`,
          option,
        ),
      ),
    );
  }
  return items;
}

/** One candidate of a variant comparison: an option and its first visual attachment. */
export interface VariantCandidate<A extends PresentedAttachment = PresentedAttachment> {
  optionId: string;
  label: string;
  item: PresentedItem<A>;
}

/**
 * The candidates of a variant comparison: the options of an `options` request
 * that carry an image or a rendered page, when at least two do; else none.
 */
export function variantCandidates<A extends PresentedAttachment>(
  request: PresentedRequest<A>,
): VariantCandidate<A>[] {
  if (request.type !== 'options') return [];
  const items = feedbackPresentedItems(request);
  const candidates: VariantCandidate<A>[] = [];
  for (const option of request.options ?? []) {
    const item = items.find(
      entry => entry.optionId === option.id && (entry.kind === 'image' || entry.kind === 'url'),
    );
    if (item) candidates.push({ optionId: option.id, label: option.label, item });
  }
  return candidates.length >= 2 ? candidates : [];
}

/** How many candidates side by side shows at once (two or three, the spec's default). */
export const SIDE_BY_SIDE_MAX = 3;

/**
 * The scale that fits a `width` x `height` item into a `boxWidth` x
 * `boxHeight` box, keeping its aspect (1:1 mode uses scale 1).
 */
export function fitScale(
  item: { width: number; height: number },
  box: { width: number; height: number },
): number {
  if (item.width <= 0 || item.height <= 0 || box.width <= 0 || box.height <= 0) return 1;
  return Math.min(box.width / item.width, box.height / item.height);
}
