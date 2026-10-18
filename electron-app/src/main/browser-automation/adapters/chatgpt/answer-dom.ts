/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Reading the latest ChatGPT answer out of the rendered conversation page.
 *
 * `ah ask` returns the answer as Markdown, so the answer is never read with
 * `textContent`, which glues headings to paragraphs, collapses tables and code
 * blocks into one run of text and repeats every formula twice (the rendered
 * KaTeX glyphs and the TeX source of the hidden MathML annotation). Two sources
 * are used instead, in order of preference:
 *
 * 1. ChatGPT's own "Copy" action on the answer turn. It serializes the answer
 *    as Markdown from the DOM, guided by `data-markdown-copy` hints
 *    (`contents`, `exclude`, `code-block`, `inline-code`). The page's clipboard
 *    writes are intercepted, so the user's clipboard is never touched and no
 *    clipboard permission is needed.
 * 2. A DOM-to-Markdown conversion of the answer (GitHub-flavoured Markdown,
 *    https://github.github.com/gfm/), used when the copy action is not found,
 *    produces nothing, or produces something implausibly short. The same
 *    conversion supplies the live text while the answer streams.
 *
 * The page structure this reads (observed on chatgpt.com, October 2026):
 *
 * - each assistant answer is a unit keyed
 *   `data-chatgpt-search-unit-key="…:assistant"`; older pages (and the test
 *   mocks) mark it `data-message-author-role="assistant"`;
 * - inside the unit, a visually hidden `<h4 class="sr-only">ChatGPT said:</h4>`
 *   precedes the Markdown root, a `div.MarkdownRoot-…` carrying
 *   `data-markdown-text-style="assistant-message"` (older pages: `.markdown`);
 * - reasoning ("Thinking", "Worked for 18m 41s") renders outside the answer
 *   unit on current pages, and as `.markdown.result-thinking` inside it on
 *   older ones;
 * - citations are inline chips wrapped in
 *   `<span data-markdown-copy="contents" data-chatgpt-copy-reference="N">`: an
 *   uploaded or pasted file is a `button[data-testid="chatgpt-library-file-citation"]`
 *   labelled e.g. "Pasted text(9)", a web source an
 *   `a[data-testid="chatgpt-citation"][href]` labelled with the site name;
 * - a code block is `div[data-code-block]` whose excluded action bar names
 *   the language ("Plain text", "SQL", …) and whose
 *   `[data-code-block-source] code` holds the source;
 * - tables sit in `div[data-markdown-table]` next to an excluded
 *   "Copy table" / "Expand table" action bar;
 * - the Copy button of an answer is `button[aria-label="Copy"]` (or
 *   `button[data-testid="copy-turn-action-button"]`) in the turn's action bar,
 *   outside the answer unit; the user message's own button is "Copy message".
 *
 * Why the old extractor returned "(9)": it treated every
 * `[data-markdown-copy="contents"]` element inside the answer as an answer
 * block. On current pages those are exactly the citation chips, so the last
 * "block" was the last file chip, and stripping its "Pasted text" label left
 * "(9)" — the counter ChatGPT appends to repeated pasted-text attachments. A
 * web-citation chip ("ZITADEL") produced the same failure in temporary chats.
 *
 * {@link readChatGptAnswer} runs inside the page (it is passed to Playwright's
 * `frame.evaluate`), so it must stay self-contained: no imports and no
 * references to anything outside its own body.
 */

/** Options for {@link readChatGptAnswer}. */
export interface ChatGptAnswerReadOptions {
  /**
   * Also run ChatGPT's own Copy action on the answer turn and return what it
   * writes to the clipboard. Only worth doing once, for the final answer.
   */
  copy?: boolean;
  /**
   * Attribute that marks assistant turns which existed before the current
   * prompt was sent (see {@link markChatGptPriorAnswers}). Marked turns are
   * never read, so a continued conversation cannot return its previous answer.
   */
  priorMarker?: string;
  /** How long to wait for the Copy action to write to the clipboard (ms). */
  copyTimeoutMs?: number;
}

/** What {@link readChatGptAnswer} found. */
export interface ChatGptAnswerRead {
  /** The answer converted from the DOM to Markdown ('' while none exists). */
  markdown: string;
  /** Plain text the Copy action wrote, when `copy` was requested and it worked. */
  copied?: string;
  /** True while the latest answer turn only holds a reasoning block. */
  thinking: boolean;
  /** Diagnostic: why the copy action produced nothing, when it did not. */
  copyError?: string;
}

/**
 * Locate the newest assistant answer and return it as Markdown (and, on
 * request, as ChatGPT's own Copy action serializes it).
 */
export async function readChatGptAnswer(
  options: ChatGptAnswerReadOptions = {},
): Promise<ChatGptAnswerRead> {
  const priorMarker = options.priorMarker ?? '';

  const TURN_SELECTOR =
    '[data-message-author-role="assistant"], [data-chatgpt-search-unit-key$=":assistant"], [data-content-search-unit-key$=":assistant"]';
  const USER_SELECTOR =
    '[data-message-author-role="user"], [data-chatgpt-search-unit-key$=":user"], [data-content-search-unit-key$=":user"]';
  const ROOT_SELECTOR =
    '[data-markdown-text-style="assistant-message"], .markdown, [class*="MarkdownRoot-"], .prose';
  const THINKING_SELECTOR = '.result-thinking';
  const FILE_CITATION_SELECTOR = '[data-testid="chatgpt-library-file-citation"]';
  const WEB_CITATION_SELECTOR = 'a[data-testid="chatgpt-citation"]';
  const COPY_BUTTON_SELECTOR =
    'button[data-testid="copy-turn-action-button"], button[aria-label="Copy"]';
  // Labels of file-citation chips on pages that predate the data-testid.
  const LEGACY_FILE_CHIP_RE = /^Pasted (?:markdown|text)(?:\s*\(\d+\))?(?:\.\w+)?$/;

  /** Keep only elements not nested inside another element of the list. */
  const outermost = (elements: Element[]): Element[] =>
    elements.filter(el => !elements.some(other => other !== el && other.contains(el)));

  // ---------------------------------------------------------------------
  // 1. The newest assistant turn that is not from before this prompt.
  // ---------------------------------------------------------------------
  const findTurn = (): Element | null => {
    let turns = outermost(Array.from(document.querySelectorAll(TURN_SELECTOR)));
    if (turns.length === 0) {
      // No turn container at all: fall back to bare answer roots.
      turns = outermost(
        Array.from(document.querySelectorAll('[data-markdown-text-style="assistant-message"]')),
      );
    }
    if (priorMarker) {
      // ChatGPT re-renders existing turns after a send, which drops the marker
      // attribute from them; their identity keys survive the re-render.
      let priorKeys: string[] = [];
      try {
        priorKeys = JSON.parse(
          document.documentElement.getAttribute(`${priorMarker}-keys`) || '[]',
        );
      } catch {
        priorKeys = [];
      }
      const turnKey = (t: Element): string =>
        t.getAttribute('data-message-id') ||
        t.getAttribute('data-chatgpt-search-message-ids') ||
        t.getAttribute('data-chatgpt-search-unit-key') ||
        t.getAttribute('data-content-search-unit-key') ||
        '';
      turns = turns.filter(t => {
        if (t.hasAttribute(priorMarker)) return false;
        const key = turnKey(t);
        return !(key && priorKeys.includes(key));
      });
    }
    return turns.length > 0 ? turns[turns.length - 1] : null;
  };

  // ---------------------------------------------------------------------
  // 2. The answer's Markdown root inside the turn.
  // ---------------------------------------------------------------------
  const findRoot = (turn: Element): { root: Element | null; thinking: boolean } => {
    const candidates = [turn, ...Array.from(turn.querySelectorAll(ROOT_SELECTOR))].filter(
      el => el.matches(ROOT_SELECTOR) && !el.closest(THINKING_SELECTOR),
    );
    const roots = outermost(candidates);
    for (let i = roots.length - 1; i >= 0; i--) {
      if ((roots[i].textContent || '').trim()) return { root: roots[i], thinking: false };
    }
    if (turn.querySelector(THINKING_SELECTOR)) {
      // Only reasoning so far; the answer has not started rendering.
      return { root: null, thinking: true };
    }
    // A turn without a recognizable Markdown root (e.g. plain text): use it whole.
    return { root: turn, thinking: false };
  };

  // ---------------------------------------------------------------------
  // 3. DOM -> GitHub-flavoured Markdown.
  // ---------------------------------------------------------------------
  const SKIP_TAGS = new Set([
    'BUTTON',
    'SCRIPT',
    'STYLE',
    'SVG',
    'TEMPLATE',
    'NOSCRIPT',
    'IMG',
    'INPUT',
    'TEXTAREA',
    'SELECT',
  ]);
  const BLOCK_TAGS = new Set([
    'ADDRESS',
    'ARTICLE',
    'ASIDE',
    'BLOCKQUOTE',
    'DETAILS',
    'DIV',
    'DL',
    'FIGURE',
    'FOOTER',
    'H1',
    'H2',
    'H3',
    'H4',
    'H5',
    'H6',
    'HEADER',
    'HR',
    'LI',
    'MAIN',
    'OL',
    'P',
    'PRE',
    'SECTION',
    'TABLE',
    'UL',
  ]);

  const isSkipped = (el: Element): boolean => {
    if (SKIP_TAGS.has(el.tagName.toUpperCase())) return true;
    if (el.matches('.sr-only, [data-conversation-role], [data-markdown-copy="exclude"]')) {
      return true;
    }
    if (el.matches(THINKING_SELECTOR)) return true;
    // A citation chip host whose only content is a file chip.
    if (el.matches(FILE_CITATION_SELECTOR)) return true;
    if (
      el.matches('[data-chatgpt-copy-reference]') &&
      el.querySelector(FILE_CITATION_SELECTOR) &&
      !el.querySelector(WEB_CITATION_SELECTOR)
    ) {
      return true;
    }
    // Legacy pasted-file chips: a leaf span/div/link whose whole text is the
    // chip label. Prose never consists of exactly that text in its own element.
    if (
      el.children.length === 0 &&
      ['SPAN', 'DIV', 'A'].includes(el.tagName.toUpperCase()) &&
      LEGACY_FILE_CHIP_RE.test((el.textContent || '').trim())
    ) {
      return true;
    }
    return false;
  };

  const isBlock = (el: Element): boolean =>
    BLOCK_TAGS.has(el.tagName.toUpperCase()) ||
    el.matches('[data-code-block], [data-markdown-table], .katex-display');

  /** TeX source of a KaTeX-rendered formula, if `el` is one. */
  const texOf = (el: Element): string | null => {
    const annotation = el.querySelector('annotation[encoding="application/x-tex"]');
    return annotation ? (annotation.textContent || '').trim() : null;
  };

  /** A fence longer than any backtick run inside `code` (CommonMark §4.5). */
  const fenceFor = (code: string): string => {
    let longest = 0;
    for (const run of code.match(/`+/g) || []) longest = Math.max(longest, run.length);
    return '`'.repeat(Math.max(3, longest + 1));
  };

  const inlineCode = (text: string): string => {
    let longest = 0;
    for (const run of text.match(/`+/g) || []) longest = Math.max(longest, run.length);
    const ticks = '`'.repeat(longest + 1);
    const pad = text.startsWith('`') || text.endsWith('`') ? ' ' : '';
    return `${ticks}${pad}${text}${pad}${ticks}`;
  };

  const LANGUAGE_ALIASES: Record<string, string> = {
    'plain text': 'text',
    plaintext: 'text',
    text: 'text',
    'c++': 'cpp',
    'c#': 'csharp',
    'f#': 'fsharp',
    'objective-c': 'objectivec',
    shell: 'sh',
  };
  const codeLanguage = (block: Element, code: Element | null): string => {
    const cls = code?.className && typeof code.className === 'string' ? code.className : '';
    const fromClass = cls.match(/(?:^|\s)language-([\w+#.-]+)/);
    if (fromClass) return fromClass[1].toLowerCase();
    // Current pages: the excluded action bar's first text is the language label.
    const bar = block.querySelector('[data-markdown-copy="exclude"]');
    const labelEl = bar?.querySelector('.truncate') ?? null;
    let label = (labelEl?.textContent || '').trim();
    if (!label && block.tagName === 'PRE') {
      // Older pages: a header div inside <pre> naming the language.
      const header = block.querySelector('div > div, div > span');
      label = (header?.textContent || '').trim();
      if (label.length > 30) label = '';
    }
    const key = label.toLowerCase();
    if (!key) return '';
    return LANGUAGE_ALIASES[key] ?? key.replace(/\s+/g, '-');
  };

  const codeBlock = (block: Element): string => {
    const code =
      block.querySelector('[data-code-block-source] code') ??
      block.querySelector('[data-code-block-source]') ??
      block.querySelector('pre code') ??
      block.querySelector('code') ??
      (block.tagName === 'PRE' ? block : null);
    const source = (code?.textContent ?? '').replace(/\n$/, '');
    const fence = fenceFor(source);
    return `${fence}${codeLanguage(block, code)}\n${source}\n${fence}`;
  };

  const inline = (node: Node): string => {
    if (node.nodeType === Node.TEXT_NODE) {
      return (node.textContent || '').replace(/\s+/g, ' ');
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return '';
    const el = node as Element;
    if (isSkipped(el)) return '';
    const tag = el.tagName.toUpperCase();
    if (el.matches('.katex')) {
      const tex = texOf(el);
      if (tex !== null) return `$${tex}$`;
    }
    if (el.matches(WEB_CITATION_SELECTOR)) {
      const href = el.getAttribute('href') || '';
      const label = (el.textContent || '').replace(/\s+/g, ' ').trim() || href;
      return href ? ` [${label.replace(/([[\]])/g, '\\$1')}](${href})` : '';
    }
    if (tag === 'BR') return '\n';
    if (tag === 'CODE' || el.matches('[data-markdown-copy="inline-code"]')) {
      const text = (el.textContent || '').replace(/\s+/g, ' ');
      return text ? inlineCode(text) : '';
    }
    const inner = Array.from(el.childNodes).map(inline).join('');
    const wrap = (mark: string) => {
      const trimmed = inner.trim();
      if (!trimmed) return inner;
      const lead = inner.match(/^\s*/)?.[0] ?? '';
      const trail = inner.match(/\s*$/)?.[0] ?? '';
      return `${lead}${mark}${trimmed}${mark}${trail}`;
    };
    if (tag === 'STRONG' || tag === 'B') return wrap('**');
    if (tag === 'EM' || tag === 'I') return wrap('*');
    if (tag === 'DEL' || tag === 'S') return wrap('~~');
    if (tag === 'A') {
      const href = el.getAttribute('href') || '';
      const text = inner.trim();
      if (!href || href.startsWith('javascript:')) return inner;
      return text && text !== href ? `[${text}](${href})` : `<${href}>`;
    }
    return inner;
  };

  const cleanInline = (text: string): string =>
    text
      .split('\n')
      .map(line => line.replace(/[ \t]+/g, ' ').trim())
      .join('\n')
      .replace(/\n{2,}/g, '\n')
      .trim();

  const tableMarkdown = (table: Element): string => {
    const rows = Array.from(table.querySelectorAll('tr'));
    if (rows.length === 0) return '';
    const cellText = (cell: Element) =>
      cleanInline(inline(cell)).replace(/\n/g, '<br>').replace(/\|/g, '\\|');
    const matrix = rows.map(r => Array.from(r.querySelectorAll('th, td')).map(cellText));
    const width = Math.max(...matrix.map(r => r.length));
    const pad = (r: string[]) => [...r, ...Array(width - r.length).fill('')];
    const line = (r: string[]) => `| ${pad(r).join(' | ')} |`;
    const out = [line(matrix[0]), `|${Array(width).fill('---').join('|')}|`];
    for (const r of matrix.slice(1)) out.push(line(r));
    return out.join('\n');
  };

  // Converts the children of `el` into a list of Markdown blocks.
  const blocks = (el: Element, listDepth = 0): string[] => {
    const out: string[] = [];
    let pending = '';
    const flush = () => {
      const text = cleanInline(pending);
      if (text) out.push(text);
      pending = '';
    };
    for (const child of Array.from(el.childNodes)) {
      if (child.nodeType !== Node.ELEMENT_NODE) {
        pending += inline(child);
        continue;
      }
      const c = child as Element;
      if (isSkipped(c)) continue;
      if (!isBlock(c)) {
        pending += inline(c);
        continue;
      }
      flush();
      out.push(...block(c, listDepth));
    }
    flush();
    return out;
  };

  const LIST_ITEM_RE = /^(?:[-*+]|\d+\.)(?:\s|$)/;
  const listMarkdown = (list: Element, depth: number): string => {
    const ordered = list.tagName.toUpperCase() === 'OL';
    let n = Number.parseInt(list.getAttribute('start') || '1', 10);
    if (!Number.isFinite(n)) n = 1;
    const items: string[] = [];
    for (const li of Array.from(list.children)) {
      if (li.tagName.toUpperCase() !== 'LI') continue;
      const marker = ordered ? `${n++}.` : '-';
      const indent = ' '.repeat(marker.length + 1);
      const body = blocks(li, depth + 1);
      // A nested list follows its item's text directly; other blocks inside one
      // item are separated by a blank line.
      const joined = body.reduce(
        (acc, part, i) =>
          i === 0 ? part : `${acc}${LIST_ITEM_RE.test(part) ? '\n' : '\n\n'}${part}`,
        '',
      );
      const text = joined
        .split('\n')
        .map((line, i) => (i === 0 ? `${marker} ${line}` : line ? `${indent}${line}` : line))
        .join('\n');
      items.push(body.length > 0 ? text : marker);
    }
    // A loose list (an item spanning several blocks) keeps blank lines.
    const loose = items.some(item => item.includes('\n\n'));
    return items.join(loose ? '\n\n' : '\n');
  };

  const block = (el: Element, listDepth: number): string[] => {
    const tag = el.tagName.toUpperCase();
    if (el.matches('[data-code-block]') || tag === 'PRE') return [codeBlock(el)];
    if (el.matches('.katex-display')) {
      const tex = texOf(el);
      return tex !== null ? [`$$\n${tex}\n$$`] : [];
    }
    if (tag === 'TABLE') return [tableMarkdown(el)];
    if (el.matches('[data-markdown-table]')) {
      const table = el.querySelector('table');
      return table ? [tableMarkdown(table)] : [];
    }
    if (/^H[1-6]$/.test(tag)) {
      const text = cleanInline(inline(el)).replace(/\n/g, ' ');
      return text ? [`${'#'.repeat(Number(tag[1]))} ${text}`] : [];
    }
    if (tag === 'HR') return ['---'];
    if (tag === 'UL' || tag === 'OL') {
      const text = listMarkdown(el, listDepth);
      return text ? [text] : [];
    }
    if (tag === 'BLOCKQUOTE') {
      const inner = blocks(el, listDepth).join('\n\n');
      return inner
        ? [
            inner
              .split('\n')
              .map(line => (line ? `> ${line}` : '>'))
              .join('\n'),
          ]
        : [];
    }
    if (tag === 'P') {
      const text = cleanInline(inline(el));
      // Hard line breaks inside a paragraph (CommonMark §6.7).
      return text ? [text.replace(/\n/g, '  \n')] : [];
    }
    return blocks(el, listDepth);
  };

  const toMarkdown = (root: Element): string =>
    blocks(root)
      .join('\n\n')
      .replace(/\n{3,}/g, '\n\n')
      .trim();

  // ---------------------------------------------------------------------
  // 4. ChatGPT's own Copy action, with the clipboard intercepted.
  // ---------------------------------------------------------------------
  const findCopyButton = (turn: Element): HTMLElement | null => {
    const insideUser = (b: Element) => b.closest(USER_SELECTOR) !== null;
    let scope: Element | null = turn;
    for (let level = 0; scope && level < 8; level++) {
      // Never climb into a container that also holds another assistant turn:
      // its Copy button would belong to a different answer.
      const turnsInScope = outermost(Array.from(scope.querySelectorAll(TURN_SELECTOR)));
      if (turnsInScope.length > 1) break;
      const buttons = Array.from(scope.querySelectorAll(COPY_BUTTON_SELECTOR)).filter(
        b => !insideUser(b),
      ) as HTMLElement[];
      if (buttons.length > 0) return buttons[buttons.length - 1];
      scope = scope.parentElement;
    }
    return null;
  };

  const copyViaChatGpt = async (turn: Element): Promise<{ text?: string; error?: string }> => {
    const button = findCopyButton(turn);
    if (!button) return { error: 'copy button not found' };

    const captured: string[] = [];
    const clipboard = navigator.clipboard as Clipboard | undefined;
    const ownWrite = clipboard ? Object.prototype.hasOwnProperty.call(clipboard, 'write') : false;
    const ownWriteText = clipboard
      ? Object.prototype.hasOwnProperty.call(clipboard, 'writeText')
      : false;
    const savedWrite = clipboard?.write;
    const savedWriteText = clipboard?.writeText;
    const onCopy = (event: Event) => {
      const data = (event as ClipboardEvent).clipboardData?.getData('text/plain');
      if (data) captured.push(data);
    };
    // File-citation chips would otherwise be serialized as their labels
    // ("Pasted text(9)"); ask ChatGPT's serializer to skip them.
    const excluded: Array<{ el: Element; previous: string | null }> = [];
    for (const chip of Array.from(turn.querySelectorAll(FILE_CITATION_SELECTOR))) {
      const host = chip.closest('[data-markdown-copy="contents"]') ?? chip;
      if (host.querySelector(WEB_CITATION_SELECTOR)) continue;
      if (excluded.some(e => e.el === host)) continue;
      excluded.push({ el: host, previous: host.getAttribute('data-markdown-copy') });
      host.setAttribute('data-markdown-copy', 'exclude');
    }
    try {
      if (clipboard) {
        clipboard.writeText = async (text: string) => {
          captured.push(String(text));
        };
        clipboard.write = async (items: ClipboardItems) => {
          for (const item of items) {
            if (item.types.includes('text/plain')) {
              captured.push(await (await item.getType('text/plain')).text());
            }
          }
        };
      }
      window.addEventListener('copy', onCopy);
      button.click();
      const deadline = Date.now() + (options.copyTimeoutMs ?? 3000);
      while (captured.length === 0 && Date.now() < deadline) {
        await new Promise(resolve => setTimeout(resolve, 50));
      }
    } catch (error) {
      return { error: `copy action failed: ${String(error)}` };
    } finally {
      window.removeEventListener('copy', onCopy);
      if (clipboard) {
        if (ownWrite) clipboard.write = savedWrite as Clipboard['write'];
        else delete (clipboard as unknown as Record<string, unknown>).write;
        if (ownWriteText) clipboard.writeText = savedWriteText as Clipboard['writeText'];
        else delete (clipboard as unknown as Record<string, unknown>).writeText;
      }
      for (const { el, previous } of excluded) {
        if (previous === null) el.removeAttribute('data-markdown-copy');
        else el.setAttribute('data-markdown-copy', previous);
      }
    }
    const text = captured.find(t => t.trim().length > 0);
    return text ? { text } : { error: 'copy action wrote nothing' };
  };

  const turn = findTurn();
  if (!turn) return { markdown: '', thinking: false };
  const { root, thinking } = findRoot(turn);
  const markdown = root ? toMarkdown(root) : '';
  if (!options.copy || !markdown) return { markdown, thinking };
  const copy = await copyViaChatGpt(turn);
  return { markdown, thinking, copied: copy.text, copyError: copy.error };
}

/**
 * Mark every assistant turn currently on the page with `marker`, so a later
 * {@link readChatGptAnswer} with the same `priorMarker` reads only the answer
 * to the prompt about to be sent. Runs inside the page; self-contained.
 *
 * @returns how many turns were marked
 */
export function markChatGptPriorAnswers(marker: string): number {
  const turns = document.querySelectorAll(
    '[data-message-author-role="assistant"], [data-chatgpt-search-unit-key$=":assistant"], [data-content-search-unit-key$=":assistant"], [data-markdown-text-style="assistant-message"]',
  );
  const keys: string[] = [];
  turns.forEach(turn => {
    turn.setAttribute(marker, '');
    const key =
      turn.getAttribute('data-message-id') ||
      turn.getAttribute('data-chatgpt-search-message-ids') ||
      turn.getAttribute('data-chatgpt-search-unit-key') ||
      turn.getAttribute('data-content-search-unit-key');
    if (key) keys.push(key);
  });
  // Identity keys outlive the elements: ChatGPT re-renders the existing turns
  // once a prompt is sent, and the re-rendered nodes lack the attribute.
  document.documentElement.setAttribute(`${marker}-keys`, JSON.stringify(keys));
  return turns.length;
}

/**
 * Choose the final answer text from a {@link readChatGptAnswer} result.
 *
 * ChatGPT's own copy output is preferred, because it is ChatGPT's Markdown for
 * the answer rather than a reconstruction. It is rejected when it is clearly
 * not the whole answer (a copy of a different, shorter message, or a truncated
 * write); the DOM conversion is the reference for that check because both are
 * Markdown of the same content and should be of similar length.
 */
export function chooseChatGptAnswer(read: ChatGptAnswerRead): string {
  const markdown = read.markdown.trim();
  const copied = tidyCopiedMarkdown(read.copied ?? '');
  if (!copied) return markdown;
  if (!markdown) return copied;
  return copied.length >= markdown.length * MIN_COPY_TO_DOM_LENGTH_RATIO ? copied : markdown;
}

/**
 * The copy output must be at least this fraction of the DOM conversion's
 * length to be trusted. The two differ only in syntax details (e.g. citation
 * links, table padding), so anything far shorter is a different message.
 */
export const MIN_COPY_TO_DOM_LENGTH_RATIO = 0.6;

/**
 * Remove the spaces ChatGPT's copy output leaves where excluded citation chips
 * were, at the end of a paragraph. Only trailing whitespace before a blank
 * line or the end is removed: two trailing spaces before a plain newline are a
 * hard line break (CommonMark §6.7) and are kept.
 */
export function tidyCopiedMarkdown(copied: string): string {
  return copied.replace(/[ \t]+(?=\n[ \t]*\n|\n?$)/g, '').trim();
}
