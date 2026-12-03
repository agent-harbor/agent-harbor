/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Reading the latest Claude reply out of the rendered claude.ai transcript.
 *
 * The page structure this reads (observed on claude.ai, 2026-12-02):
 *
 * - the transcript is `[data-testid="transcript-list"]` (`role="feed"`), one
 *   `article[data-transcript-row]` per turn, marked
 *   `data-perf-row="human"` or `data-perf-row="assistant"`;
 * - a human turn holds a visually hidden `<h3>You said: …</h3>`,
 *   `[data-testid="user-message"]` with the prompt, and a
 *   `[data-testid="user-message-actions"]` toolbar whose `<time>` reads
 *   "just now". Reading the whole turn's text therefore yields
 *   "<prompt>just now" — the exact wrong answer `ah ask` returned on
 *   2026-12-02, when a generic `[class*="message"]` sweep landed on it;
 * - an assistant turn is `[data-testid="assistant-message"]` carrying
 *   `data-is-streaming="true|false"`; it too starts with a hidden `<h3>` and
 *   its action toolbar is marked `data-find-omitted`;
 * - when the account cannot answer (e.g. "Usage limit reached"), the
 *   assistant turn is empty (`[data-empty]`) apart from a
 *   `[data-testid="message-warning"]` banner (`role="status"`).
 *
 * Earlier UIs used `[data-message-role]`, `.font-claude-message` and
 * `[data-testid="chat-message-content"]`; those stay as fallbacks, but only
 * ever inside an assistant turn, never as a page-wide sweep.
 *
 * The reader is a self-contained function so it can be passed to
 * `frame.evaluate` and exercised against static fixtures in real Chromium.
 */

/** What {@link readClaudeLatestReply} saw in the transcript. */
export interface ClaudeTranscriptSnapshot {
  /** Number of human turns rendered. */
  userTurns: number;
  /** Number of assistant turns rendered. */
  assistantTurns: number;
  /** Text of the latest assistant turn's answer, without chrome ('' if none yet). */
  text: string;
  /** Whether the latest assistant turn says it is still streaming. */
  streaming: boolean;
  /**
   * Text of a warning banner shown in place of (or beside) the answer, such as
   * "Usage limit reached", or null when none is shown.
   */
  warning: string | null;
  /**
   * Text of the page's turn-failure regions (`failed-send-status-region`,
   * `hub-turn-failure-announcer`, `hub-composer-notices`, or a
   * `message-warning` outside an assistant turn), or null when they are empty.
   * On 2026-12-02 a reply at Max effort on a usage-limited account opened an
   * assistant turn, then removed it; the outcome is reported only here.
   */
  failure: string | null;
}

/**
 * In-page reader for the latest Claude reply. Must stay self-contained: it is
 * serialized into the page by `frame.evaluate`, so it may not reference
 * anything outside its own body.
 */
export function readClaudeLatestReply(): ClaudeTranscriptSnapshot {
  const ASSISTANT_TURN =
    '[data-testid="assistant-message"], article[data-perf-row="assistant"], [data-message-role="assistant"]';
  const USER_TURN =
    '[data-testid="user-message"], article[data-perf-row="human"], [data-message-role="user"]';

  // A turn may match more than one selector (the article and the message
  // inside it); count outermost matches only.
  const outermost = (selector: string): Element[] => {
    const all = Array.from(document.querySelectorAll(selector));
    return all.filter(el => !all.some(other => other !== el && other.contains(el)));
  };

  const userTurns = outermost(USER_TURN).length;
  const assistants = outermost(ASSISTANT_TURN);
  const last = assistants[assistants.length - 1];

  const failureText = Array.from(
    document.querySelectorAll(
      '[data-testid="failed-send-status-region"], [data-testid="hub-turn-failure-announcer"], ' +
        '[data-testid="hub-composer-notices"], [data-testid="message-warning"]',
    ),
  )
    .filter(el => !el.closest('[data-testid="assistant-message"]'))
    .map(el => (el.textContent || '').replace(/\s+/g, ' ').trim())
    .filter(Boolean)
    .join(' | ');
  const failure = failureText || null;

  if (!last) {
    return { userTurns, assistantTurns: 0, text: '', streaming: false, warning: null, failure };
  }

  const streamingAttr =
    last.getAttribute('data-is-streaming') ??
    last.querySelector('[data-is-streaming]')?.getAttribute('data-is-streaming') ??
    last.getAttribute('data-perf-row-streaming');
  const streaming = streamingAttr === 'true';

  const warningEl = last.querySelector('[data-testid="message-warning"]');
  const warning = warningEl
    ? (warningEl.textContent || '').replace(/\s+/g, ' ').trim() || null
    : null;

  // Chrome to skip: hidden headings ("Claude said:"), toolbars, timestamps,
  // buttons, and the warning banner (reported separately). The live tree is
  // walked rather than a stripped clone, which would lose block boundaries.
  const SKIP =
    'h3[data-find-omitted], [data-find-omitted], [role="toolbar"], [data-testid$="-actions"], ' +
    '[data-testid="message-warning"], [data-empty-reply-banners], time, button, ' +
    'style, script, svg, [aria-hidden="true"], [hidden]';
  const BLOCK = /^(P|DIV|LI|UL|OL|PRE|H[1-6]|TABLE|TR|BLOCKQUOTE|SECTION|ARTICLE|HR|BR|DL|DT|DD)$/;
  const textOf = (root: Element): string => {
    const parts: string[] = [];
    const walk = (node: Node): void => {
      if (node.nodeType === Node.TEXT_NODE) {
        parts.push(node.nodeValue || '');
        return;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) return;
      const el = node as Element;
      if (el !== root && el.matches(SKIP)) return;
      const block = BLOCK.test(el.tagName);
      if (block) parts.push('\n');
      if (el.tagName === 'TD' || el.tagName === 'TH') parts.push(' | ');
      el.childNodes.forEach(walk);
      if (block) parts.push('\n');
    };
    walk(root);
    return parts
      .join('')
      .replace(/[ \t]+\n/g, '\n')
      .replace(/\n[ \t]+/g, '\n')
      .replace(/\n{3,}/g, '\n\n')
      .trim();
  };

  // Prefer the rendered answer body when it is identifiable; fall back to the
  // whole turn minus its chrome.
  const body =
    last.querySelector('.standard-markdown, .font-claude-response, .font-claude-message') ??
    last.querySelector('[data-testid="chat-message-content"]') ??
    last.querySelector('.prose, [class*="markdown"]') ??
    last;
  const text = textOf(body);

  return { userTurns, assistantTurns: assistants.length, text, streaming, warning, failure };
}

/**
 * Whether a warning banner means the account cannot answer right now (usage
 * or rate limit), as opposed to an informational notice.
 */
export function isClaudeLimitWarning(warning: string | null): boolean {
  return (
    warning !== null &&
    /usage limit|rate limit|out of (free )?messages|limit reached/i.test(warning)
  );
}
