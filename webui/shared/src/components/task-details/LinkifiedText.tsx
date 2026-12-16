/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * LinkifiedText -- renders activity text with click-to-open file links.
 *
 * Given a plain-text string and the click-to-open source-map spans that the
 * executor resolved for it (delivered as `SessionEvent::LinkSpans`), this
 * component renders the text with the linked ranges as buttons. Clicking a
 * unique link opens the file (via `onOpenFileLink`); an ambiguous link
 * (multiple candidate targets) opens a small popover to disambiguate. A web
 * address (`urls`) opens in a new tab. Text with no target is rendered inert.
 * The component performs NO path detection of its own -- it only consumes the
 * spans it is given (see `specs/Clickable-Identifiers.md`).
 */

import { Present } from '../common/Present';
import { For, Show, createSignal, type JSX } from 'solid-js';

import { format, t, tn } from '../../l10n';
import type { LinkSpan, LinkTarget } from '../../lib/hit-test.js';
import { spanResolution } from '../../lib/hit-test.js';
import { linkifyActivityText, type UrlSpan } from '../../lib/linkify.js';

/** Handler invoked when the user opens a resolved file link. */
export type OpenFileLinkHandler = (target: LinkTarget) => void;

export interface LinkifiedTextProps {
  /** The raw activity text (the coordinate system the spans index into). */
  text: string;
  /** Activity link spans resolved for this text. */
  spans?: LinkSpan[];
  /** Web addresses in this text; each opens in a new tab. */
  urls?: readonly UrlSpan[];
  /** Invoked with the chosen target when a link is opened. */
  onOpenFileLink?: OpenFileLinkHandler;
  /** Optional class applied to the wrapping element. */
  class?: string;
}

/** Format a target's `path` with any `:line[:col]` suffix for display. */
function targetLabel(target: LinkTarget): string {
  let label = target.path;
  if (target.line !== undefined && target.line !== null) {
    label += `:${target.line}`;
    if (target.col !== undefined && target.col !== null) {
      label += `:${target.col}`;
    }
  }
  return label;
}

/**
 * A single linked run. Unique targets open directly; ambiguous targets open a
 * candidate popover.
 */
function FileLink(props: {
  span: LinkSpan;
  text: string;
  onOpenFileLink?: OpenFileLinkHandler;
}): JSX.Element {
  const [showPopover, setShowPopover] = createSignal(false);
  const isAmbiguous = () => spanResolution(props.span) === 'ambiguous';
  const candidatesTitle = () => {
    const count = props.span.targets.length;
    return format(
      tn('{$count} candidate - click to choose', '{$count} candidates - click to choose', {
        count,
      }),
    );
  };

  const handleClick = (event: MouseEvent) => {
    event.preventDefault();
    event.stopPropagation();
    const targets = props.span.targets;
    if (targets.length === 1) {
      props.onOpenFileLink?.(targets[0]!);
      return;
    }
    // Ambiguous: toggle the disambiguation popover.
    setShowPopover(open => !open);
  };

  const chooseTarget = (target: LinkTarget) => {
    setShowPopover(false);
    props.onOpenFileLink?.(target);
  };

  return (
    <span class="relative inline-block">
      <button
        type="button"
        class={`
          cursor-pointer break-all rounded-sm px-0.5 font-medium text-brand underline
          decoration-brand/40 underline-offset-2
          hover:decoration-brand focus:outline-none focus-ring
        `}
        data-testid="activity-file-link"
        data-file-path={props.span.targets[0]?.path ?? ''}
        data-ambiguous={isAmbiguous() ? 'true' : 'false'}
        aria-haspopup={isAmbiguous() ? 'menu' : undefined}
        title={isAmbiguous() ? candidatesTitle() : targetLabel(props.span.targets[0]!)}
        onClick={handleClick}
      >
        {props.text}
      </button>
      <Show when={isAmbiguous() && showPopover()}>
        <div
          class={`
            absolute start-0 top-full z-20 mt-1 min-w-[16rem] max-w-[24rem] overflow-hidden
            popup-surface
          `}
          role="menu"
          data-testid="activity-file-link-popover"
        >
          <div class="border-b border-bdr px-3 py-1.5 text-xs font-semibold text-muted">
            {format(t`Choose a file`)}
          </div>
          <For each={props.span.targets}>
            {target => (
              <button
                type="button"
                role="menuitem"
                class={`
                  block w-full truncate px-3 py-1.5 text-start text-xs text-heading
                  hover:bg-surface-hover focus:bg-surface-hover focus:outline-none
                `}
                data-testid="activity-file-link-candidate"
                data-file-path={target.path}
                title={targetLabel(target)}
                dir="ltr"
                onClick={event => {
                  event.preventDefault();
                  event.stopPropagation();
                  chooseTarget(target);
                }}
              >
                {targetLabel(target)}
              </button>
            )}
          </For>
        </div>
      </Show>
    </span>
  );
}

/**
 * A web address. It opens in a new tab without giving the opened page a handle
 * on this one (`noopener`) or the page's address (`noreferrer`):
 * https://html.spec.whatwg.org/multipage/links.html#link-type-noopener
 */
function UrlLink(props: { url: string; text: string }): JSX.Element {
  const openTitle = () => {
    const url = props.url;
    return format(t({ comment: 'url: a web address' })`Open ${url} in a new tab`);
  };
  return (
    <a
      href={props.url}
      target="_blank"
      rel="noopener noreferrer"
      class={`
        break-all rounded-sm px-0.5 font-medium text-brand underline decoration-brand/40
        underline-offset-2
        hover:decoration-brand focus:outline-none focus-ring
      `}
      data-testid="activity-url-link"
      title={openTitle()}
    >
      {props.text}
    </a>
  );
}

/**
 * Renders `text` with the linked ranges from `spans` as clickable file links.
 * When there are no linkable spans the text renders verbatim.
 */
export function LinkifiedText(props: LinkifiedTextProps): JSX.Element {
  const segments = () => linkifyActivityText(props.text, props.spans ?? [], props.urls ?? []);

  return (
    <span class={props.class} data-testid="linkified-text">
      <For each={segments()}>
        {segment => (
          <Present
            when={segment.span}
            fallback={
              <Present when={segment.url} fallback={<span>{segment.text}</span>}>
                {url => <UrlLink url={url()} text={segment.text} />}
              </Present>
            }
          >
            {span => (
              <FileLink
                span={span()}
                text={segment.text}
                {...(props.onOpenFileLink ? { onOpenFileLink: props.onOpenFileLink } : {})}
              />
            )}
          </Present>
        )}
      </For>
    </span>
  );
}

export default LinkifiedText;
