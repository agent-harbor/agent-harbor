/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The derived-mockup disclaimer, as every surface presents it
 * (Design-First Product Development M4).
 *
 * A mockup derived from the user's own product looks almost right, so every
 * place it approximates reads as a defect or as an unrequested redesign. The
 * disclaimer — this is a mockup, not the real product; differences are
 * artifacts of the mockup, not proposed changes — is therefore a property of
 * the attachment (`derived: { disclaimer }` on the wire), and this module is
 * the one place a surface turns that property into something shown:
 *
 * - {@link presentFeedbackAttachment} is how a surface gets an attachment to
 *   render. A derived attachment comes back with its disclaimer attached to
 *   the presentation, which is frozen, so the two cannot be separated; an
 *   attachment whose marker arrived without its disclaimer (or with any other
 *   text) is refused with a {@link MockupDisclaimerError} instead of being
 *   presented.
 * - {@link requestMockupDisclaimer} is the same rule for a surface that lists
 *   a request without rendering its mockup (the editor's reply banner).
 * - {@link readDerivedMarker} reads the marker where it travels without an
 *   attachment (the tray's feed, which lists a request it cannot show).
 * - {@link assertMockupDisclaimerShown} is the render-time gate a surface runs
 *   over the text it actually rendered (the tray's menu and notification).
 *
 * An attachment that names a `sourceCapture` is derived by definition, so it
 * is presented with the disclaimer whether or not its author set the marker
 * (specs/Agent-Feedback.md § "Derived mockups"). The rules mirror the
 * contract's (`FeedbackAttachmentWire` in
 * crates/ah-rest-api-contract/src/types.rs): the server already refuses every
 * malformed marker, and the renderer refuses them again so that no surface
 * depends on what reached it having passed through that server.
 */

import { DERIVED_MOCKUP_DISCLAIMER } from '@agent-harbor/rest-client';

export { DERIVED_MOCKUP_DISCLAIMER };

/** The first half of the disclaimer: this is a mockup, not the product. */
const MOCKUP_HALF = 'This is a visual mockup, not a rendering of your actual product.';
/** The second half: differences are mockup artifacts, not proposed changes. */
const DIFFERENCES_HALF =
  'Differences from your real screens are artifacts of the mockup, not proposed changes.';

// The halves are how surfaces lay the disclaimer out (two lines, or a lead
// and a body); they must be exactly the contract's text, split. Checked once
// at load so a contract change that is not reflected here fails loudly
// everywhere rather than rendering a stale half.
if (`${MOCKUP_HALF} ${DIFFERENCES_HALF}` !== DERIVED_MOCKUP_DISCLAIMER) {
  throw new Error('mockup-disclaimer-vm: the disclaimer halves drifted from the contract text');
}

/** The disclaimer a surface shows with a derived mockup. */
export interface MockupDisclaimer {
  /** The whole text, exactly as the contract fixes it. */
  readonly text: typeof DERIVED_MOCKUP_DISCLAIMER;
  /** That this is a mockup rather than a rendering of the real product. */
  readonly mockup: string;
  /** That differences are mockup artifacts rather than proposed changes. */
  readonly differences: string;
}

/** The one disclaimer, shared and immutable. */
export const MOCKUP_DISCLAIMER: MockupDisclaimer = Object.freeze({
  text: DERIVED_MOCKUP_DISCLAIMER,
  mockup: MOCKUP_HALF,
  differences: DIFFERENCES_HALF,
});

/**
 * A derived attachment that cannot be presented with its disclaimer, or a
 * surface that rendered one without it. Surfaces show this as a refusal in
 * place of the mockup; they never fall back to showing the mockup bare.
 */
export class MockupDisclaimerError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'MockupDisclaimerError';
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function attachmentLabel(attachment: Record<string, unknown>): string {
  const id = attachment['id'];
  const src = attachment['src'];
  return typeof id === 'string' && id.length > 0
    ? id
    : typeof src === 'string' && src.length > 0
      ? src
      : '(unnamed attachment)';
}

/**
 * The disclaimer one attachment calls for, read strictly from the attachment
 * as it arrived: `undefined` for an attachment that is not a derived mockup,
 * {@link MOCKUP_DISCLAIMER} for one that is.
 *
 * Throws {@link MockupDisclaimerError} for every spelling of the marker
 * without its disclaimer: a non-object marker (`true`), a marker with a
 * missing, empty or altered disclaimer, a marker with fields beside the
 * disclaimer, and a `disclaimer` outside the marker.
 */
export function attachmentMockupDisclaimer(attachment: unknown): MockupDisclaimer | undefined {
  if (!isRecord(attachment)) {
    throw new MockupDisclaimerError('feedback attachment must be an object');
  }
  const label = attachmentLabel(attachment);
  if ('disclaimer' in attachment) {
    throw new MockupDisclaimerError(
      `attachment '${label}': a mockup disclaimer travels inside the derived marker, never on its own`,
    );
  }
  const derived = attachment['derived'];
  if (derived === undefined || derived === null) {
    // A mockup built from a captured screen of the real product is derived
    // by definition; forgetting the marker does not make it less so.
    const sourceCapture = attachment['sourceCapture'];
    return sourceCapture !== undefined && sourceCapture !== null ? MOCKUP_DISCLAIMER : undefined;
  }
  return readDerivedMarker(derived, `attachment '${label}'`);
}

/**
 * Read a derived marker (`{ disclaimer }`) wherever it travels -- on an
 * attachment, or on a surface feed item that lists a request about a derived
 * mockup. `undefined` and `null` mean "not derived"; anything else must be
 * exactly the marker with its disclaimer, or this throws
 * {@link MockupDisclaimerError} naming `where`.
 */
export function readDerivedMarker(derived: unknown, where: string): MockupDisclaimer | undefined {
  if (derived === undefined || derived === null) return undefined;
  if (!isRecord(derived)) {
    throw new MockupDisclaimerError(`${where} is marked derived without its disclaimer`);
  }
  const extra = Object.keys(derived).filter(key => key !== 'disclaimer');
  if (extra.length > 0) {
    throw new MockupDisclaimerError(
      `${where} is marked derived with unexpected field(s) beside its disclaimer: ${extra.join(', ')}`,
    );
  }
  if (derived['disclaimer'] !== DERIVED_MOCKUP_DISCLAIMER) {
    throw new MockupDisclaimerError(
      `${where} is marked derived without its disclaimer (${
        typeof derived['disclaimer'] === 'string'
          ? 'the text is not the required disclaimer'
          : 'the disclaimer is missing'
      })`,
    );
  }
  return MOCKUP_DISCLAIMER;
}

/** An attachment as a surface may render it. */
export interface PresentedAttachment<T> {
  /** The attachment itself. */
  readonly attachment: T;
  /**
   * The disclaimer to show with it, present exactly when the attachment is a
   * derived mockup. A surface renders it wherever it renders the mockup.
   */
  readonly disclaimer: MockupDisclaimer | undefined;
}

/**
 * Present one attachment for rendering. The presentation is frozen, so a
 * derived attachment's disclaimer cannot be dropped from it on the way to
 * the screen; an attachment whose marker cannot be honoured is refused with a
 * {@link MockupDisclaimerError} rather than presented without it.
 */
export function presentFeedbackAttachment<T>(attachment: T): PresentedAttachment<T> {
  return Object.freeze({ attachment, disclaimer: attachmentMockupDisclaimer(attachment) });
}

/** The parts of a feedback request that can carry attachments. */
export interface RequestWithAttachments {
  readonly attachments?: readonly unknown[] | null | undefined;
  readonly options?: readonly unknown[] | null | undefined;
}

/**
 * The disclaimer a request calls for: present when any of its attachments,
 * its own or an option's, is a derived mockup. Every attachment is checked,
 * so a single malformed marker anywhere refuses the whole request — a
 * surface that lists a request must not present it as an ordinary one when
 * one of its mockups lost its disclaimer.
 */
export function requestMockupDisclaimer(
  request: RequestWithAttachments,
): MockupDisclaimer | undefined {
  const attachments: unknown[] = [...(request.attachments ?? [])];
  for (const option of request.options ?? []) {
    if (isRecord(option) && Array.isArray(option['attachments'])) {
      attachments.push(...(option['attachments'] as unknown[]));
    }
  }
  let disclaimer: MockupDisclaimer | undefined;
  for (const attachment of attachments) {
    disclaimer = attachmentMockupDisclaimer(attachment) ?? disclaimer;
  }
  return disclaimer;
}

function flatten(text: string): string {
  return text.replace(/\s+/g, ' ');
}

/**
 * The render-time gate: throws {@link MockupDisclaimerError} unless
 * `rendered` — the text a surface actually produced — contains both halves of
 * `disclaimer`. A no-op when there is no disclaimer to show.
 */
export function assertMockupDisclaimerShown(
  disclaimer: MockupDisclaimer | undefined,
  rendered: string,
  surface: string,
): void {
  if (!disclaimer) return;
  const shown = flatten(rendered);
  for (const half of [disclaimer.mockup, disclaimer.differences]) {
    if (!shown.includes(half)) {
      throw new MockupDisclaimerError(
        `${surface} presented a derived mockup without its disclaimer ("${half}")`,
      );
    }
  }
}
