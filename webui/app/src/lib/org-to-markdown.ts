/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An org document as Markdown, for the safe Markdown renderer
 * (`webui-shared/components/markdown`): the workspace index shows an issue file this way
 * (specs/Workspace-Index.md, WSIX-AREQ4). It covers what issue files use
 * (ah-lib/specs/Issue-Files.md § Document Structure): `#+TITLE:`, `*`
 * headings, property drawers, source and example blocks, Markdown fences
 * written inside org, `=verbatim=` and `~code~`, and `[[link][text]]`. Anything
 * else passes through as text; the renderer escapes it.
 */

const FENCE = '```';

function dedent(lines: string[]): string[] {
  const indents = lines.filter(l => l.trim() !== '').map(l => /^ */.exec(l)![0].length);
  const cut = indents.length ? Math.min(...indents) : 0;
  return lines.map(l => l.slice(Math.min(cut, /^ */.exec(l)![0].length)));
}

function inline(line: string): string {
  return line
    .replace(
      /\[\[([^\]]+)\]\[([^\]]+)\]\]/g,
      (_m, url: string, text: string) => `[${text}](${url})`,
    )
    .replace(/\[\[([^\]]+)\]\]/g, (_m, url: string) => `<${url}>`)
    .replace(
      /(^|[\s(])[=~]([^\s=~](?:[^=~]*[^\s=~])?)[=~](?=$|[\s.,;:!?)])/g,
      (_m, pre: string, code: string) =>
        code.includes('`') ? `${pre}\`\` ${code} \`\`` : `${pre}\`${code}\``,
    );
}

/** One section's body (the lines between two headings) as Markdown. */
function body(lines: string[]): string[] {
  const out: string[] = [];
  let fence: 'md' | 'org' | null = null;
  let drawer: Array<[string, string]> | null = null;
  for (const raw of dedent(lines)) {
    const trimmed = raw.trim();
    if (fence === 'org') {
      if (/^#\+end_(src|example)\b/i.test(trimmed)) {
        out.push(FENCE);
        fence = null;
      } else {
        out.push(raw);
      }
      continue;
    }
    if (fence === 'md') {
      out.push(raw);
      if (trimmed.startsWith(FENCE)) fence = null;
      continue;
    }
    if (drawer) {
      if (/^:end:$/i.test(trimmed)) {
        if (drawer.length) {
          // A property list, label then value, that wraps in a narrow
          // sidebar (no table header to clip, WSI-31).
          for (const [k, v] of drawer) out.push(`- **${k}:** ${inline(v)}`);
          out.push('');
        }
        drawer = null;
      } else {
        const prop = /^:([^:\s]+):\s*(.*)$/.exec(trimmed);
        if (prop) drawer.push([prop[1]!, prop[2]!]);
      }
      continue;
    }
    if (/^:properties:$/i.test(trimmed)) {
      drawer = [];
      continue;
    }
    const src = /^#\+begin_(src|example)\b\s*(\S*)/i.exec(trimmed);
    if (src) {
      out.push(`${FENCE}${src[1]!.toLowerCase() === 'src' ? src[2] : 'text'}`);
      fence = 'org';
      continue;
    }
    if (/^#\+(begin|end)_quote\b/i.test(trimmed)) {
      out.push('');
      continue;
    }
    if (trimmed.startsWith(FENCE)) {
      out.push(raw);
      fence = 'md';
      continue;
    }
    // Other `#+KEYWORD:` lines are settings, not content.
    if (/^#\+\w+:/.test(trimmed)) continue;
    out.push(inline(raw));
  }
  if (fence) out.push(FENCE);
  return out;
}

export interface OrgToMarkdownOptions {
  /** Render `#+TITLE:` as a top heading (default); false drops it, for a page that shows it already. */
  title?: boolean;
}

export function orgToMarkdown(org: string, options: OrgToMarkdownOptions = {}): string {
  const lines = org.replace(/\r\n?/g, '\n').split('\n');
  const out: string[] = [];
  let section: string[] = [];
  const flush = () => {
    out.push(...body(section));
    section = [];
  };
  let inFence = false;
  for (const line of lines) {
    // A heading-looking line inside a fence is code.
    if (/^\s*(```|#\+begin_(src|example)|#\+end_(src|example))/i.test(line)) inFence = !inFence;
    const title = /^#\+title:\s*(.*)$/i.exec(line);
    const heading = inFence ? null : /^(\*+)\s+(.*)$/.exec(line);
    if (title && !inFence) {
      flush();
      if (options.title !== false) out.push(`# ${inline(title[1]!.trim())}`, '');
    } else if (heading) {
      flush();
      const level = Math.min(6, heading[1]!.length + 1);
      out.push('', `${'#'.repeat(level)} ${inline(heading[2]!.trim())}`, '');
    } else {
      section.push(line);
    }
  }
  flush();
  return out
    .join('\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

const BLOCK_START = /^\s*([-*+]\s|\d+[.)]\s|#{1,6}\s|>|\||```|<!--|\[\^)/;

/**
 * Prepare spec or issue prose for the renderer, which keeps every newline: a
 * hard-wrapped paragraph is joined into one line (fences, lists, tables,
 * headings and quotes keep their lines; a list item's wrapped continuation
 * joins its item), and a link to a relative path (another spec file, which the
 * page cannot open) becomes its text.
 */
export function prepareProse(markdown: string): string {
  const out: string[] = [];
  let fence = false;
  for (const line of markdown.split('\n')) {
    const fenceLine = line.trimStart().startsWith('```');
    const previous = out.length ? out[out.length - 1]! : '';
    const joinable =
      !fence &&
      !fenceLine &&
      line.trim() !== '' &&
      previous.trim() !== '' &&
      !BLOCK_START.test(line) &&
      !/^\s*(```|\||#{1,6}\s)/.test(previous) &&
      !/ {2}$/.test(previous);
    if (joinable) out[out.length - 1] = `${previous.trimEnd()} ${line.trim()}`;
    else out.push(line);
    if (fenceLine) fence = !fence;
  }
  return out
    .join('\n')
    .replace(/(?<!!)\[([^\]]+)\]\((?!https?:|mailto:|#)[^)\s]+\)/g, (_m, text: string) => text);
}

/**
 * One line of org text (an issue's `:area:` or title) as plain text: the
 * `=verbatim=` / `~code~` markers and link brackets removed (WSI-16).
 */
export function orgInlineText(line: string): string {
  return plainProse(inline(line));
}

/** A card's preview of Markdown prose: one paragraph of plain text, inline markup removed. */
export function plainProse(markdown: string): string {
  return prepareProse(markdown)
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/(\*\*|__|`)/g, '')
    .replace(/^\s*([-*+]|\d+[.)]|#{1,6}|>)\s+/gm, '')
    .replace(/\s+/g, ' ')
    .trim();
}
