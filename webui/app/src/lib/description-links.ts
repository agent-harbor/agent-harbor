/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The links in a feedback option's description (specs/Agent-Feedback.md
 * § "Related options": "Each option's description (its implications) and its
 * links show beside it. A workspace path opens in the files sidebar"). The
 * paths and URLs are found and resolved by the terminal's own resolver
 * ({@link TerminalLinkResolver.linksInText}, TLINK-AREQ2), against the
 * workspace of the session that asked; this module only cuts the text into
 * the segments a view draws. Text that does not resolve stays plain.
 */

import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';

import {
  describeTerminalLink,
  type ResolvedTextLink,
  type TerminalLinkResolver,
} from './terminal-smart-links';

/** One piece of a description: plain text, a file to open, or a page to open. */
export type DescriptionSegment =
  | { kind: 'text'; text: string }
  /** Opens `target` in the files sidebar; `title` says so. */
  | { kind: 'file'; text: string; target: LinkTarget; title: string }
  /** Opens `url` in a new tab; `title` says so. */
  | { kind: 'url'; text: string; url: string; title: string };

/**
 * `text` cut at its resolved `links` (sorted, non-overlapping, as
 * {@link TerminalLinkResolver.linksInText} returns them). A file link with
 * several candidates opens the first, the resolver's best ranked; a session
 * link (which a description does not produce) stays text.
 */
export function descriptionSegments(
  text: string,
  links: readonly ResolvedTextLink[],
): DescriptionSegment[] {
  const segments: DescriptionSegment[] = [];
  let at = 0;
  const plain = (until: number) => {
    if (until > at) segments.push({ kind: 'text', text: text.slice(at, until) });
  };
  for (const link of links) {
    if (link.start < at || link.end > text.length) continue;
    const covered = text.slice(link.start, link.end);
    const title = describeTerminalLink(link);
    if (link.action.kind === 'file' && link.action.targets.length > 0) {
      plain(link.start);
      segments.push({ kind: 'file', text: covered, target: link.action.targets[0]!, title });
      at = link.end;
    } else if (link.action.kind === 'url') {
      plain(link.start);
      segments.push({ kind: 'url', text: covered, url: link.action.url, title });
      at = link.end;
    }
  }
  plain(text.length);
  return segments;
}

/** The resolver's text entry point, which is all a description needs of it. */
export type DescriptionLinkResolver = Pick<TerminalLinkResolver, 'linksInText'>;

/**
 * The segments of `text`, its paths resolved in `sessionId`'s workspace; the
 * whole text as one plain segment when there is no resolver.
 */
export async function linkDescription(
  resolver: DescriptionLinkResolver | undefined,
  sessionId: string | undefined,
  text: string,
): Promise<DescriptionSegment[]> {
  if (!resolver) return [{ kind: 'text', text }];
  const links = await resolver.linksInText(text, sessionId).catch(() => []);
  return descriptionSegments(text, links);
}
