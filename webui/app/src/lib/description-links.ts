/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The links in a feedback option's description (specs/Agent-Feedback.md
 * § "Related options": "Each option's description (its implications) and its
 * links show beside it. A workspace path opens in the files sidebar"). The
 * paths and URLs are found and resolved by the terminal's own resolver
 * ({@link TerminalLinkResolver.linksInText}, TLINK-AREQ2), against the
 * workspace of the session that asked. This module is only the glue between
 * that resolver and the shared renderer: it maps the resolved links to the
 * spans `LinkifiedText` draws, the same renderer as the activity feed's, so a
 * path with several candidates gets the same popover in both. Text that does
 * not resolve stays plain.
 */

import { createEffect, createSignal, on, onCleanup, type Accessor } from 'solid-js';
import { SPAN_ACTIVITY, type LinkSpan } from '@agent-harbor/webui-shared/lib/hit-test';
import type { UrlSpan } from '@agent-harbor/webui-shared/lib/linkify';

import type { ResolvedTextLink, TerminalLinkResolver } from './terminal-smart-links';

/** A description's links, in the shapes `LinkifiedText` takes. */
export interface DescriptionLinks {
  /** Workspace files, as activity-text spans over the description. */
  spans: LinkSpan[];
  /** Web addresses. */
  urls: UrlSpan[];
}

/** No links: the description renders as plain text. */
export const NO_DESCRIPTION_LINKS: DescriptionLinks = { spans: [], urls: [] };

/**
 * `links` (as {@link TerminalLinkResolver.linksInText} returns them) as the
 * shared renderer's spans. Every candidate of a file link is kept, so the
 * renderer asks which one to open; a session link (which a description does
 * not produce) stays text.
 */
export function descriptionLinks(links: readonly ResolvedTextLink[]): DescriptionLinks {
  const spans: LinkSpan[] = [];
  const urls: UrlSpan[] = [];
  for (const link of links) {
    if (link.action.kind === 'file' && link.action.targets.length > 0) {
      spans.push({
        kind: SPAN_ACTIVITY,
        start: link.start,
        end: link.end,
        line: null,
        targets: link.action.targets,
      });
    } else if (link.action.kind === 'url') {
      urls.push({ start: link.start, end: link.end, url: link.action.url });
    }
  }
  return { spans, urls };
}

/** The resolver's text entry point, which is all a description needs of it. */
export type DescriptionLinkResolver = Pick<TerminalLinkResolver, 'linksInText'>;

/** Finds a description's links; what the question form is given. */
export type DescriptionLinker = (text: string) => Promise<DescriptionLinks>;

/**
 * The links of `text`, its paths resolved in `sessionId`'s workspace; none
 * when there is no resolver or the resolver fails.
 */
export async function linkDescription(
  resolver: DescriptionLinkResolver | undefined,
  sessionId: string | undefined,
  text: string,
): Promise<DescriptionLinks> {
  if (!resolver) return NO_DESCRIPTION_LINKS;
  const links = await resolver.linksInText(text, sessionId).catch(() => []);
  return descriptionLinks(links);
}

/**
 * The links of the description `text()`, following it: none until the linker
 * answers, and an answer for an older text (or after the owner is disposed)
 * is dropped. Call it inside the component that draws the description.
 */
export function createDescriptionLinks(
  text: Accessor<string>,
  linker: Accessor<DescriptionLinker | undefined>,
): Accessor<DescriptionLinks> {
  const [links, setLinks] = createSignal<DescriptionLinks>(NO_DESCRIPTION_LINKS);
  createEffect(
    on([text, linker] as const, ([current, linkify]) => {
      setLinks(NO_DESCRIPTION_LINKS);
      if (!linkify) return;
      let live = true;
      onCleanup(() => {
        live = false;
      });
      void linkify(current).then(
        next => {
          if (live) setLinks(next);
        },
        () => undefined,
      );
    }),
  );
  return links;
}
